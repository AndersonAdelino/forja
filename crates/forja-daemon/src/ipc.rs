use std::io;
use std::sync::Arc;
use std::time::Instant;

use forja_core::{AppPaths, Event, RunResult, StoreHandle, VERSION};
use forja_protocol::{
    AuthToken, Command, ErrorCode, ErrorInfo, IncomingConnection, IpcServer, MAX_FRAME_BYTES,
    Response, ResponseBody, ResponsePayload,
};
use tokio::sync::Semaphore;

use crate::output::redact;
use crate::permissions::Answer;
use crate::supervisor::Supervisor;
use crate::{checks, instance, job, metrics, setup};

const MAX_CLIENTS: usize = 8;

/// Agents may not use the IPC at all (ADR 0003, option c): a client inside an agent run's job
/// (the agent or any descendant) is refused before the handshake, whatever token it holds.
/// Fails closed: a client whose process cannot be identified or checked is refused too. The
/// whole connection is refused, not single commands: agents have no legitimate IPC use, and
/// real clients (the UI, the CLI) are live processes of the user, always checkable.
/// Returns the journal payload (pid and reason, never the token) when refused.
fn refusal(incoming: &IncomingConnection) -> Option<String> {
    let (pid, reason) = match incoming.client_process_id() {
        Err(_) => (None, "client process unknown"),
        Ok(pid) => match job::is_agent_process(pid) {
            Ok(false) => return None,
            Ok(true) => (Some(pid), "client is inside an agent run"),
            Err(_) => (Some(pid), "client process cannot be checked"),
        },
    };
    // ponytail: one event per refused connection; rate-limit if an agent floods the journal.
    Some(serde_json::json!({ "pid": pid, "reason": reason }).to_string())
}

pub(crate) async fn serve(
    server: IpcServer,
    token: AuthToken,
    paths: AppPaths,
    store: StoreHandle,
    supervisor: Supervisor,
    started_at: Instant,
) -> io::Result<()> {
    let client_slots = Arc::new(Semaphore::new(MAX_CLIENTS));
    loop {
        let permit = client_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        let incoming = server.accept().await?;
        let token = token.clone();
        let paths = paths.clone();
        let store = store.clone();
        let supervisor = supervisor.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Some(refusal) = refusal(&incoming) {
                // Dropping `incoming` closes the pipe without a reply.
                let _ = store
                    .append_events(vec![("ipc_refused".to_owned(), refusal)])
                    .await;
                return;
            }
            let Ok(mut connection) = incoming.authenticate(&token).await else {
                return;
            };
            loop {
                let request = match connection.receive().await {
                    Ok(request) => request,
                    Err(_) => return,
                };
                let request_id = request.request_id.clone();
                if let Err(error) = request.validate() {
                    if connection
                        .respond(&Response::error(request_id, error))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }

                match request.command {
                    Command::Ping => {
                        let response = Response::success(
                            request_id,
                            ResponseBody::Pong {
                                daemon_version: VERSION.to_owned(),
                            },
                        );
                        if connection.respond(&response).await.is_err() {
                            return;
                        }
                    }
                    Command::GetDiagnostics => {
                        let response = match metrics::snapshot(started_at) {
                            Ok(metrics) => {
                                Response::success(request_id, ResponseBody::Diagnostics(metrics))
                            }
                            Err(_) => Response::error(
                                request_id,
                                ErrorInfo::new(ErrorCode::Internal, "process metrics failed"),
                            ),
                        };
                        if connection.respond(&response).await.is_err() {
                            return;
                        }
                    }
                    command @ (Command::Replay { .. }
                    | Command::Recent { .. }
                    | Command::RunOutput { .. }) => {
                        let keep_newest = matches!(command, Command::Recent { .. });
                        let events = match command {
                            Command::Replay { after, limit } => {
                                store.replay(after, limit as usize).await
                            }
                            Command::Recent { limit } => store.recent(limit as usize).await,
                            Command::RunOutput { id, after, limit } => {
                                store.run_output(id, after, limit as usize).await
                            }
                            _ => unreachable!("matched journal commands only"),
                        };
                        let response = match events {
                            Ok(events) => Response::success(
                                request_id,
                                ResponseBody::Replay {
                                    events: fit_in_frame(events, keep_newest),
                                },
                            ),
                            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                                Response::error(
                                    request_id,
                                    ErrorInfo::new(ErrorCode::InvalidRequest, error.to_string()),
                                )
                            }
                            Err(_) => Response::error(
                                request_id,
                                ErrorInfo::new(ErrorCode::Internal, "SQLite replay failed"),
                            ),
                        };
                        if connection.respond(&response).await.is_err() {
                            return;
                        }
                    }
                    Command::StartRun {
                        scenario,
                        project_id,
                        prompt,
                        runtime,
                        permission_mode,
                    } => {
                        let result = supervisor
                            .start(scenario, project_id, prompt, runtime, permission_mode)
                            .await
                            .map(ResponseBody::Run);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::ListPendingPermissions { run_id } => {
                        let result =
                            supervisor
                                .pending_permissions(run_id)
                                .await
                                .map(|permissions| ResponseBody::Permissions {
                                    run_id,
                                    permissions,
                                });
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::AnswerPermission {
                        run_id,
                        request_id: permission_id,
                        allow,
                        once,
                    } => {
                        let answer = if allow {
                            Answer::Allow { once }
                        } else {
                            Answer::Deny
                        };
                        let result = supervisor
                            .answer_permission(run_id, &permission_id, answer)
                            .await
                            .map(|()| ResponseBody::PermissionAnswered);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::GetRun { id } => {
                        let result = store.get_run(id).await.and_then(|run| {
                            run.map(ResponseBody::Run).ok_or_else(|| {
                                io::Error::new(io::ErrorKind::NotFound, "run not found")
                            })
                        });
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::ListRuns { limit } => {
                        // File lists would not fit one frame; `GetRun` carries them.
                        let result = store.list_runs(limit as usize).await.map(|mut runs| {
                            for run in &mut runs {
                                if let Some(RunResult::Kept { files, .. }) = &mut run.result {
                                    files.clear();
                                }
                            }
                            ResponseBody::Runs { runs }
                        });
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::CancelRun { id } => {
                        let result = supervisor.cancel(id).await.map(ResponseBody::Run);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::DiscardResult { id } => {
                        let result = supervisor.discard_result(id).await.map(ResponseBody::Run);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::ListCleanableResults { limit } => {
                        let result = store
                            .cleanable_results(limit as usize)
                            .await
                            .map(without_file_lists);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::CleanResults { ids } => {
                        let result = supervisor.clean_results(ids).await.map(without_file_lists);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::AddProject { path, name } => {
                        let result = store
                            .add_project(path, name)
                            .await
                            .map(ResponseBody::Project);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::ListProjects { limit } => {
                        let result = store
                            .list_projects(limit as usize)
                            .await
                            .map(|projects| ResponseBody::Projects { projects });
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::RemoveProject { id } => {
                        let result = store.remove_project(id).await.map(ResponseBody::Project);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::HireEmployee {
                        project_id,
                        name,
                        role_id,
                        role_version,
                    } => {
                        let result = store
                            .hire_employee(project_id, name, role_id, role_version)
                            .await
                            .map(ResponseBody::Employee);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::ListEmployees { project_id, limit } => {
                        let result = store
                            .list_employees(project_id, limit as usize)
                            .await
                            .map(|employees| ResponseBody::Employees { employees });
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::RemoveEmployee { id } => {
                        let result = store.remove_employee(id).await.map(ResponseBody::Employee);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    command @ (Command::CreateWorkItem { .. }
                    | Command::GetWorkItem { .. }
                    | Command::ListWorkItems { .. }
                    | Command::StartWorkItem { .. }
                    | Command::AcceptWorkItem { .. }
                    | Command::RejectWorkItem { .. }
                    | Command::DeleteWorkItem { .. }
                    | Command::AddMemoryNote { .. }
                    | Command::EditMemoryNote { .. }
                    | Command::DeleteMemoryNote { .. }
                    | Command::ListMemoryNotes { .. }) => {
                        let result = work_item_command(&store, &supervisor, command).await;
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::GetSetupStatus { refresh } => {
                        let result = tokio::task::spawn_blocking(move || setup::status(refresh))
                            .await
                            .map(ResponseBody::SetupStatus)
                            .map_err(io::Error::other);
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Command::InitRepository { path } => {
                        let result =
                            tokio::task::spawn_blocking(move || setup::init_repository(&path))
                                .await
                                .map_err(io::Error::other)
                                .and_then(|result| result)
                                .map(|path| ResponseBody::RepositoryInitialized { path });
                        if connection
                            .respond(&run_response(request_id, result))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    command @ (Command::GetProjectChecks { .. }
                    | Command::SetProjectChecks { .. }
                    | Command::DetectProjectChecks { .. }
                    | Command::GetEvidence { .. }
                    | Command::GetResultDiff { .. }) => {
                        let response = match evidence_command(&store, command).await {
                            Ok(body) => fit_diff(request_id, body),
                            Err(error) => run_response(request_id, Err(error)),
                        };
                        if connection.respond(&response).await.is_err() {
                            return;
                        }
                    }
                    Command::Shutdown => {
                        let response =
                            Response::success(request_id, ResponseBody::ShutdownAccepted);
                        if connection.respond(&response).await.is_err() {
                            return;
                        }
                        let _ = instance::request_shutdown(&paths);
                        return;
                    }
                }
            }
        });
    }
}

async fn work_item_command(
    store: &StoreHandle,
    supervisor: &Supervisor,
    command: Command,
) -> io::Result<ResponseBody> {
    match command {
        Command::CreateWorkItem {
            employee_id,
            title,
            description,
        } => store
            .create_work_item(employee_id, title, description)
            .await
            .map(ResponseBody::WorkItem),
        Command::GetWorkItem { id } => store.get_work_item(id).await.map(ResponseBody::WorkItem),
        Command::ListWorkItems {
            project_id,
            employee_id,
            limit,
        } => store
            .list_work_items(project_id, employee_id, limit as usize)
            .await
            .map(|work_items| ResponseBody::WorkItems { work_items }),
        Command::StartWorkItem {
            id,
            permission_mode,
        } => supervisor
            .start_work_item(id, permission_mode)
            .await
            .map(ResponseBody::Run),
        Command::AcceptWorkItem { id } => store
            .decide_work_item(id, true)
            .await
            .map(ResponseBody::WorkItem),
        Command::RejectWorkItem { id } => store
            .decide_work_item(id, false)
            .await
            .map(ResponseBody::WorkItem),
        Command::DeleteWorkItem { id } => {
            store.delete_work_item(id).await.map(ResponseBody::WorkItem)
        }
        Command::AddMemoryNote {
            employee_id,
            content,
        } => {
            refuse_credentials(&content)?;
            store
                .add_memory_note(employee_id, content)
                .await
                .map(ResponseBody::MemoryNote)
        }
        Command::EditMemoryNote { id, content } => {
            refuse_credentials(&content)?;
            store
                .edit_memory_note(id, content)
                .await
                .map(ResponseBody::MemoryNote)
        }
        Command::DeleteMemoryNote { id } => store
            .delete_memory_note(id)
            .await
            .map(ResponseBody::MemoryNote),
        Command::ListMemoryNotes { employee_id } => store
            .list_memory_notes(employee_id)
            .await
            .map(|notes| ResponseBody::MemoryNotes { notes }),
        _ => unreachable!("matched work item and memory commands only"),
    }
}

/// Checks are set only here, by the human: agents cannot open an IPC session at all.
async fn evidence_command(store: &StoreHandle, command: Command) -> io::Result<ResponseBody> {
    match command {
        Command::GetProjectChecks { project_id } => store
            .get_project_checks(project_id)
            .await
            .map(|checks| ResponseBody::ProjectChecks { project_id, checks }),
        Command::SetProjectChecks { project_id, checks } => store
            .set_project_checks(project_id, checks)
            .await
            .map(|checks| ResponseBody::ProjectChecks { project_id, checks }),
        Command::DetectProjectChecks { project_id } => {
            let repo = std::path::PathBuf::from(store.get_project(project_id).await?.path);
            let checks = tokio::task::spawn_blocking(move || checks::detect(&repo))
                .await
                .map_err(io::Error::other)?;
            Ok(ResponseBody::SuggestedChecks { project_id, checks })
        }
        Command::GetEvidence { run_id } => {
            store.get_evidence(run_id).await.map(ResponseBody::Evidence)
        }
        Command::GetResultDiff { run_id } => checks::result_diff(store, run_id)
            .await
            .map(ResponseBody::ResultDiff),
        _ => unreachable!("matched evidence commands only"),
    }
}

/// A diff's patch is cut (on a character boundary) until the reply fits one IPC frame.
fn fit_diff(request_id: String, mut body: ResponseBody) -> Response {
    const BUDGET: usize = MAX_FRAME_BYTES - 1024;
    loop {
        let response = Response::success(request_id.clone(), body);
        let size = serde_json::to_vec(&response).map_or(usize::MAX, |bytes| bytes.len());
        let ResponsePayload::Ok {
            body: ResponseBody::ResultDiff(mut diff),
        } = response.payload
        else {
            return response;
        };
        if size <= BUDGET || diff.patch.is_empty() {
            return Response::success(request_id, ResponseBody::ResultDiff(diff));
        }
        // Proportional: escaping makes JSON up to six times the raw size.
        let len = diff.patch.len();
        let mut end = (len as u128 * BUDGET as u128 / size as u128) as usize;
        end = end.min(len - 1);
        while !diff.patch.is_char_boundary(end) {
            end -= 1;
        }
        diff.patch.truncate(end);
        diff.patch_truncated = true;
        body = ResponseBody::ResultDiff(diff);
    }
}

/// File lists would not fit one frame; `GetRun` carries them.
fn without_file_lists(mut runs: Vec<forja_core::Run>) -> ResponseBody {
    for run in &mut runs {
        if let Some(RunResult::Kept { files, .. }) = &mut run.result {
            files.clear();
        }
    }
    ResponseBody::Runs { runs }
}

/// A note the journal's redaction would mask is refused rather than stored: notes go to the
/// model verbatim. Best effort, with the limits of [`redact`].
fn refuse_credentials(content: &str) -> io::Result<()> {
    if redact(content) != content {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "note looks like it contains a credential; remove it",
        ));
    }
    Ok(())
}

/// Maps run, project and employee errors to typed protocol errors; unexpected failures stay generic.
fn run_response(request_id: String, result: io::Result<ResponseBody>) -> Response {
    match result {
        Ok(body) => Response::success(request_id, body),
        Err(error) => {
            let (code, message) = match error.kind() {
                io::ErrorKind::AlreadyExists => (ErrorCode::Conflict, error.to_string()),
                io::ErrorKind::InvalidInput => (ErrorCode::InvalidRequest, error.to_string()),
                io::ErrorKind::NotFound => (ErrorCode::NotFound, error.to_string()),
                _ => (ErrorCode::Internal, "operation failed".to_owned()),
            };
            Response::error(request_id, ErrorInfo::new(code, message))
        }
    }
}

/// Output events can be large. Journal replies are trimmed to fit one IPC frame, keeping the
/// oldest events for `Replay` and the newest for `Recent`. Clients page by sequence number, so
/// a short page is normal and never loses events.
fn fit_in_frame(mut events: Vec<Event>, keep_newest: bool) -> Vec<Event> {
    const BUDGET: usize = MAX_FRAME_BYTES - 1024;
    let size =
        |event: &Event| serde_json::to_vec(event).map_or(usize::MAX, |bytes| bytes.len() + 1);
    let mut used = 0_usize;
    let mut keep = 0_usize;
    let sizes: Vec<usize> = if keep_newest {
        events.iter().rev().map(size).collect()
    } else {
        events.iter().map(size).collect()
    };
    for size in sizes {
        // Always keep one event: a single event is far below the frame limit.
        if keep > 0 && used.saturating_add(size) > BUDGET {
            break;
        }
        used = used.saturating_add(size);
        keep += 1;
    }
    if keep_newest {
        events.drain(..events.len() - keep);
    } else {
        events.truncate(keep);
    }
    events
}

#[cfg(test)]
mod tests {
    use forja_core::ResultDiff;

    use super::*;

    #[test]
    fn a_large_diff_is_cut_on_a_character_boundary_to_fit_one_frame() {
        // Control characters take six bytes each in JSON; "é" takes two raw bytes.
        let patch = "é\u{1}".repeat(200 * 1024);
        let diff = ResultDiff {
            run_id: 1,
            base_commit: "a".repeat(40),
            head_commit: "b".repeat(40),
            files: Vec::new(),
            total_files: 1,
            additions: 1,
            deletions: 0,
            patch,
            patch_truncated: false,
        };
        let response = fit_diff("r1".to_owned(), ResponseBody::ResultDiff(diff));
        assert!(serde_json::to_vec(&response).unwrap().len() <= MAX_FRAME_BYTES - 1024);
        let ResponsePayload::Ok {
            body: ResponseBody::ResultDiff(diff),
        } = response.payload
        else {
            panic!("expected a diff")
        };
        assert!(diff.patch_truncated && !diff.patch.is_empty());

        // Other bodies pass through untouched.
        let pong = ResponseBody::Pong {
            daemon_version: "x".to_owned(),
        };
        let response = fit_diff("r2".to_owned(), pong.clone());
        assert_eq!(response, Response::success("r2".to_owned(), pong));
    }
}
