use std::io;
use std::sync::Arc;
use std::time::Instant;

use forja_core::{AppPaths, StoreHandle, VERSION};
use forja_protocol::{AuthToken, Command, ErrorCode, ErrorInfo, IpcServer, Response, ResponseBody};
use tokio::sync::Semaphore;

use crate::{instance, metrics};

const MAX_CLIENTS: usize = 8;

pub(crate) async fn serve(
    server: IpcServer,
    token: AuthToken,
    paths: AppPaths,
    store: StoreHandle,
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
        tokio::spawn(async move {
            let _permit = permit;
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
                    command @ (Command::Replay { .. } | Command::Recent { .. }) => {
                        let events = match command {
                            Command::Replay { after, limit } => {
                                store.replay(after, limit as usize).await
                            }
                            Command::Recent { limit } => store.recent(limit as usize).await,
                            _ => unreachable!("matched journal commands only"),
                        };
                        let response = match events {
                            Ok(events) => {
                                Response::success(request_id, ResponseBody::Replay { events })
                            }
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
