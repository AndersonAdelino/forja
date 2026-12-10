mod acp;
mod checks;
mod cleanup;
mod git;
mod instance;
mod ipc;
mod job;
mod logging;
mod metrics;
mod output;
mod permissions;
mod runtime;
mod setup;
mod supervisor;

use std::env;
use std::io;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use forja_core::{AppPaths, DaemonStatus, Store, VERSION, sanitize_log_message};
use forja_protocol::{AuthToken, Command as IpcCommand, IpcClient, IpcServer, ResponseBody};
use instance::AcquireResult;
use logging::Logger;

const STOP_TIMEOUT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    match run_cli() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("forjad: {}", sanitize_log_message(&error.to_string()));
            ExitCode::from(1)
        }
    }
}

fn run_cli() -> io::Result<ExitCode> {
    let mut arguments = env::args().skip(1);
    let Some(command) = arguments.next() else {
        print_help();
        return Ok(ExitCode::from(2));
    };
    if arguments.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected exactly one command; run 'forjad --help'",
        ));
    }

    match command.as_str() {
        "--help" | "-h" | "help" => {
            print_help();
            Ok(ExitCode::SUCCESS)
        }
        "--version" | "-V" => {
            println!("forjad {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        "run" => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let result = runtime.block_on(run_daemon());
            // Dropping the runtime would wait for blocking work such as the first-run probes
            // (seconds). `stop` has already returned by then and the installer deletes
            // forjad.exe next, so the process must end now.
            runtime.shutdown_background();
            result
        }
        "stop" => {
            let paths = AppPaths::discover()?;
            if instance::request_shutdown(&paths)? {
                // The installer replaces forjad.exe right after this returns.
                let deadline = Instant::now() + STOP_TIMEOUT;
                while instance::is_running(&paths)? {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "daemon did not stop in time",
                        ));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                println!("daemon stopped");
            } else {
                println!("daemon is not running");
            }
            Ok(ExitCode::SUCCESS)
        }
        "status" => {
            let paths = AppPaths::discover()?;
            if instance::is_running(&paths)? {
                println!("running");
                Ok(ExitCode::SUCCESS)
            } else {
                println!("stopped");
                Ok(ExitCode::from(3))
            }
        }
        "diagnostics" => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(show_diagnostics())
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown command '{command}'; run 'forjad --help'"),
        )),
    }
}

async fn show_diagnostics() -> io::Result<ExitCode> {
    let started = std::time::Instant::now();
    let paths = AppPaths::discover()?;
    let mut client = IpcClient::connect(&paths).await?;
    let metrics = match client.call(IpcCommand::GetDiagnostics).await {
        Ok(ResponseBody::Diagnostics(metrics)) => metrics,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "daemon returned an invalid diagnostics response",
            ));
        }
        Err(error) => return Err(error),
    };
    let replayed_events = match client.call(IpcCommand::Replay { after: 0, limit: 1 }).await {
        Ok(ResponseBody::Replay { events }) => events.len(),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "daemon returned an invalid replay response",
            ));
        }
        Err(error) => return Err(error),
    };
    let ipc_latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let output = serde_json::json!({
        "ipc_latency_ms": ipc_latency_ms,
        "metrics": metrics,
        "replayed_events": replayed_events,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(io::Error::other)?
    );
    Ok(ExitCode::SUCCESS)
}

async fn run_daemon() -> io::Result<ExitCode> {
    let paths = AppPaths::discover()?;
    let guard = match instance::InstanceGuard::acquire(&paths)? {
        AcquireResult::Acquired(guard) => guard,
        AcquireResult::AlreadyRunning => {
            println!("daemon is already running");
            return Ok(ExitCode::SUCCESS);
        }
    };

    paths.ensure_root()?;
    let logger = Arc::new(Logger::open(&paths.log_path())?);
    let token = AuthToken::load_or_create(&paths)?;
    let ipc_server = IpcServer::bind(&paths)?;
    let store = Store::open(&paths).inspect_err(|error| {
        logger.info(&format!("could not open the database: {error}"));
    })?;
    if let Some(backup) = store.migration_backup() {
        logger.info(&format!(
            "database backed up before its schema migration: {}",
            backup.display()
        ));
    }
    store.handle().record_status(DaemonStatus::Running).await?;
    logger.info(&format!(
        "daemon started; version={VERSION}; pid={}",
        std::process::id()
    ));
    // Before serving IPC, so no client sees or collides with a run nobody is supervising.
    if let Some(run) = store.handle().recover_runs().await? {
        logger.info(&format!("recovered orphan run {}; marked failed", run.id));
    }
    match store.handle().recover_evidence().await {
        Ok(0) => {}
        Ok(count) => logger.info(&format!(
            "{count} run(s) had checks running; marked interrupted"
        )),
        Err(error) => logger.info(&format!("could not recover running checks: {error}")),
    }
    cleanup::recover(&store.handle(), &paths, &logger).await;
    checks::sweep(&store.handle(), &paths, &logger).await;
    cleanup::compact_journal(&store.handle(), &logger).await;

    let raw_handle = guard.wait_handle();
    let mut shutdown_wait =
        tokio::task::spawn_blocking(move || instance::wait_for_shutdown(raw_handle));

    let supervisor = supervisor::Supervisor::new(store.handle(), paths.clone(), logger.clone())?;
    let ipc = ipc::serve(
        ipc_server,
        token,
        paths.clone(),
        store.handle(),
        supervisor.clone(),
        std::time::Instant::now(),
    );
    tokio::pin!(ipc);
    let ipc_error = tokio::select! {
        result = &mut shutdown_wait => {
            join_result(result)??;
            None
        }
        result = tokio::signal::ctrl_c() => {
            result?;
            guard.signal_shutdown()?;
            join_result(shutdown_wait.await)??;
            None
        }
        result = &mut ipc => {
            Some(match result {
                Ok(()) => io::Error::other("IPC server stopped unexpectedly"),
                Err(error) => error,
            })
        }
    };

    // Before the store closes: an active run must be terminated and recorded, and its blocking
    // wait must end or the process would outlive "stop".
    supervisor.shutdown().await;
    // The one piece of blocking work that must not be cut in half.
    setup::finish_init();
    store.handle().record_status(DaemonStatus::Stopped).await?;
    store.shutdown().await?;
    logger.info("daemon stopped cleanly");
    if let Some(error) = ipc_error {
        Err(error)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn join_result(
    result: Result<io::Result<()>, tokio::task::JoinError>,
) -> io::Result<io::Result<()>> {
    result.map_err(|error| io::Error::other(format!("shutdown waiter failed: {error}")))
}

fn print_help() {
    println!(
        "Forja daemon {VERSION}\n\n\
         Usage: forjad <COMMAND>\n\n\
         Commands:\n  \
           run       Run the daemon in the foreground\n  \
           stop      Shut the daemon down and wait for it to exit\n  \
           status    Report whether this user's daemon is running\n  \
           diagnostics Print real process metrics and replay over IPC\n  \
           --version Print the daemon version"
    );
}
