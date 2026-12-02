use std::io;
use std::sync::Arc;

use forja_core::{AppPaths, VERSION};
use forja_protocol::{AuthToken, Command, IpcServer, Response, ResponseBody};
use tokio::sync::Semaphore;

use crate::instance;

const MAX_CLIENTS: usize = 8;

pub(crate) async fn serve(server: IpcServer, token: AuthToken, paths: AppPaths) -> io::Result<()> {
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
