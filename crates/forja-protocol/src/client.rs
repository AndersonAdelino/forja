use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use forja_core::AppPaths;
use interprocess::local_socket::tokio::Stream;
use tokio::time::timeout;

use crate::auth::AuthToken;
use crate::frame::{read_frame, write_frame};
use crate::server::{connect_stream, endpoint};
use crate::types::{ClientHello, HandshakeResponse};
use crate::{
    Command, ErrorCode, PROTOCOL_VERSION, Request, Response, ResponseBody, ResponsePayload,
};

const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// For commands that answer only after git ran (and, for a cancel, after the agent's grace and
/// the process tree's exit). On a loaded machine they exceed `IO_TIMEOUT`, and the caller saw a
/// failure for something that then happened anyway.
const SLOW_TIMEOUT: Duration = Duration::from_secs(30);
/// `InitRepository` adds and commits a whole folder; the daemon bounds it at 270 s.
const INIT_TIMEOUT: Duration = Duration::from_secs(300);

fn response_timeout(command: &Command) -> Duration {
    match command {
        Command::InitRepository { .. } => INIT_TIMEOUT,
        // Two OpenCode probes of up to 20 s each, run side by side.
        Command::GetSetupStatus { .. }
        | Command::StartRun { .. }
        | Command::StartWorkItem { .. }
        | Command::CancelRun { .. }
        | Command::DiscardResult { .. }
        | Command::CleanResults { .. }
        | Command::GetResultDiff { .. } => SLOW_TIMEOUT,
        _ => IO_TIMEOUT,
    }
}

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub struct IpcClient {
    stream: Stream,
}

impl IpcClient {
    pub async fn connect(paths: &AppPaths) -> io::Result<Self> {
        let token = AuthToken::load(paths)?;
        Self::connect_with_token(paths, &token).await
    }

    pub async fn connect_with_token(paths: &AppPaths, token: &AuthToken) -> io::Result<Self> {
        let mut stream = timeout(IO_TIMEOUT, connect_stream(&endpoint(paths)))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC connection timed out"))??;
        let hello = ClientHello {
            protocol_version: PROTOCOL_VERSION,
            token: token.to_hex(),
        };
        timeout(IO_TIMEOUT, write_frame(&mut stream, &hello))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC handshake timed out"))??;
        let response: HandshakeResponse = timeout(IO_TIMEOUT, read_frame(&mut stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC handshake timed out"))??;
        match response {
            HandshakeResponse::Ready {
                protocol_version, ..
            } if protocol_version == PROTOCOL_VERSION => Ok(Self { stream }),
            HandshakeResponse::Ready { .. } => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "daemon returned an unsupported IPC protocol version",
            )),
            HandshakeResponse::Error { error } => {
                let kind = if error.code == ErrorCode::AuthenticationFailed {
                    io::ErrorKind::PermissionDenied
                } else {
                    io::ErrorKind::InvalidData
                };
                Err(io::Error::new(kind, error.message))
            }
        }
    }

    pub async fn call(&mut self, command: Command) -> io::Result<ResponseBody> {
        let request_id = format!(
            "desktop-{}-{}",
            std::process::id(),
            NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
        );
        let response = self.request(Request::new(request_id, command)).await?;
        match response.payload {
            ResponsePayload::Ok { body } => Ok(body),
            ResponsePayload::Err { error } => Err(io::Error::other(format!(
                "{:?}: {}",
                error.code, error.message
            ))),
        }
    }

    pub async fn request(&mut self, request: Request) -> io::Result<Response> {
        let expected_id = request.request_id.clone();
        let response_timeout = response_timeout(&request.command);
        timeout(IO_TIMEOUT, write_frame(&mut self.stream, &request))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC request timed out"))??;
        let response: Response = timeout(response_timeout, read_frame(&mut self.stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC response timed out"))??;
        if response.protocol_version != PROTOCOL_VERSION || response.request_id != expected_id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC response has a mismatched request ID or protocol version",
            ));
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_wait_for_git_get_the_long_timeout() {
        for command in [
            Command::StartWorkItem {
                id: 1,
                permission_mode: None,
            },
            Command::CancelRun { id: 1 },
            Command::DiscardResult { id: 1 },
            Command::CleanResults { ids: vec![1] },
            Command::GetSetupStatus { refresh: true },
        ] {
            assert_eq!(response_timeout(&command), SLOW_TIMEOUT, "{command:?}");
        }
        assert_eq!(response_timeout(&Command::Ping), IO_TIMEOUT);
        let init = Command::InitRepository {
            path: "C:\\x".to_owned(),
        };
        assert_eq!(response_timeout(&init), INIT_TIMEOUT);
    }
}
