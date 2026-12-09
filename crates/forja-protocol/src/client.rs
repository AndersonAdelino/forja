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
/// A cancel answers only after the run's end is recorded and its worktree is removed: an ACP
/// agent that ignores `session/cancel` is killed after a 3 s grace, then git cleans up. On a
/// loaded machine that could exceed `IO_TIMEOUT`, so the caller saw a failure for a cancel that worked.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(30);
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
        let response_timeout = match request.command {
            Command::CancelRun { .. } => CANCEL_TIMEOUT,
            _ => IO_TIMEOUT,
        };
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
