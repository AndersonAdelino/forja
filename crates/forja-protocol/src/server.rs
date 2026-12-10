use std::io;
use std::time::Duration;

use forja_core::{AppPaths, VERSION};
use interprocess::local_socket::tokio::{Listener, Stream, prelude::*};
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName};
use interprocess::os::windows::local_socket::ListenerOptionsExt;
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use tokio::time::timeout;

use crate::auth::AuthToken;
use crate::frame::{read_frame, write_frame};
use crate::security::{current_user_sddl, wide_cstring};
use crate::types::{ClientHello, HandshakeResponse};
use crate::{ErrorCode, ErrorInfo, PROTOCOL_VERSION, Request, Response};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct IpcServer {
    listener: Listener,
}

impl IpcServer {
    pub fn bind(paths: &AppPaths) -> io::Result<Self> {
        Self::bind_with_sddl(&endpoint(paths), &current_user_sddl()?)
    }

    fn bind_with_sddl(endpoint: &str, sddl: &str) -> io::Result<Self> {
        let name = endpoint.to_ns_name::<GenericNamespaced>()?;
        let wide_sddl = wide_cstring(sddl)?;
        let descriptor = SecurityDescriptor::deserialize(wide_sddl.as_ucstr())?;
        let listener = ListenerOptions::new()
            .name(name)
            .security_descriptor(descriptor)
            .create_tokio()?;
        Ok(Self { listener })
    }

    pub async fn accept(&self) -> io::Result<IncomingConnection> {
        let stream = self.listener.accept().await?;
        Ok(IncomingConnection { stream })
    }
}

pub struct IncomingConnection {
    stream: Stream,
}

impl IncomingConnection {
    /// Process id of the client, recorded by the kernel when it connected
    /// (`GetNamedPipeClientProcessId`); the client cannot choose it.
    pub fn client_process_id(&self) -> io::Result<u32> {
        self.stream
            .peer_creds()?
            .pid()
            .ok_or_else(|| io::Error::other("the pipe has no client process id"))
    }

    pub async fn authenticate(mut self, token: &AuthToken) -> io::Result<IpcConnection> {
        let hello: ClientHello = timeout(HANDSHAKE_TIMEOUT, read_frame(&mut self.stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC handshake timed out"))??;

        if hello.protocol_version != PROTOCOL_VERSION {
            let error = ErrorInfo::new(
                ErrorCode::VersionMismatch,
                format!("expected protocol version {PROTOCOL_VERSION}"),
            );
            write_frame(&mut self.stream, &HandshakeResponse::Error { error }).await?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "client uses an unsupported IPC protocol version",
            ));
        }
        if !token.verify(&hello.token) {
            let error =
                ErrorInfo::new(ErrorCode::AuthenticationFailed, "IPC authentication failed");
            write_frame(&mut self.stream, &HandshakeResponse::Error { error }).await?;
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "IPC authentication failed",
            ));
        }

        write_frame(
            &mut self.stream,
            &HandshakeResponse::Ready {
                protocol_version: PROTOCOL_VERSION,
                daemon_version: VERSION.to_owned(),
            },
        )
        .await?;
        Ok(IpcConnection {
            stream: self.stream,
        })
    }
}

#[derive(Debug)]
pub struct IpcConnection {
    stream: Stream,
}

impl IpcConnection {
    pub async fn receive(&mut self) -> io::Result<Request> {
        read_frame(&mut self.stream).await
    }

    pub async fn respond(&mut self, response: &Response) -> io::Result<()> {
        write_frame(&mut self.stream, response).await
    }
}

pub(crate) async fn connect_stream(endpoint: &str) -> io::Result<Stream> {
    let name = endpoint.to_ns_name::<GenericNamespaced>()?;
    Stream::connect(name).await
}

pub fn endpoint(paths: &AppPaths) -> String {
    format!("forja-genesis-{}", paths.instance_key())
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use forja_core::AppPaths;
    use tokio::io::AsyncWriteExt;

    use super::{IpcServer, connect_stream, endpoint};
    use crate::frame::write_frame;
    use crate::{AuthToken, Command, IpcClient};

    #[tokio::test(flavor = "current_thread")]
    async fn authenticated_clients_can_reconnect() {
        let directory = TestDirectory::new("reconnect");
        let paths = AppPaths::at(directory.path());
        let token = AuthToken::generate().unwrap();
        let server = IpcServer::bind(&paths).unwrap();
        let server_token = token.clone();

        let task = tokio::spawn(async move {
            for _ in 0..2 {
                let incoming = server.accept().await.unwrap();
                let mut connection = incoming.authenticate(&server_token).await.unwrap();
                let request = connection.receive().await.unwrap();
                connection
                    .respond(&crate::Response::success(
                        request.request_id,
                        crate::ResponseBody::Pong {
                            daemon_version: forja_core::VERSION.to_owned(),
                        },
                    ))
                    .await
                    .unwrap();
            }
        });

        for _ in 0..2 {
            let mut client = IpcClient::connect_with_token(&paths, &token).await.unwrap();
            let body = client.call(Command::Ping).await.unwrap();
            assert!(matches!(body, crate::ResponseBody::Pong { .. }));
        }
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_client_process_id_is_the_connecting_process() {
        let directory = TestDirectory::new("pid");
        let paths = AppPaths::at(directory.path());
        let server = IpcServer::bind(&paths).unwrap();
        let _client = connect_stream(&endpoint(&paths)).await.unwrap();
        let incoming = server.accept().await.unwrap();
        assert_eq!(incoming.client_process_id().unwrap(), std::process::id());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn invalid_tokens_are_rejected_without_disclosure() {
        let directory = TestDirectory::new("auth");
        let paths = AppPaths::at(directory.path());
        let server = IpcServer::bind(&paths).unwrap();
        let token = AuthToken::generate().unwrap();
        let task = tokio::spawn(async move {
            let incoming = server.accept().await.unwrap();
            incoming.authenticate(&token).await.unwrap_err()
        });

        let wrong = AuthToken::generate().unwrap();
        let error = IpcClient::connect_with_token(&paths, &wrong)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!error.to_string().contains(&wrong.to_hex()));
        assert_eq!(task.await.unwrap().kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn malformed_and_oversized_frames_are_rejected() {
        let directory = TestDirectory::new("frames");
        let paths = AppPaths::at(directory.path());
        let server = IpcServer::bind(&paths).unwrap();
        let token = AuthToken::generate().unwrap();
        let task = tokio::spawn(async move {
            let incoming = server.accept().await.unwrap();
            incoming.authenticate(&token).await.unwrap_err()
        });

        let mut stream = connect_stream(&endpoint(&paths)).await.unwrap();
        stream
            .write_all(&((crate::MAX_FRAME_BYTES + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        stream.flush().await.unwrap();
        assert_eq!(task.await.unwrap().kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pipe_acl_denies_principals_outside_its_dacl() {
        let directory = TestDirectory::new("acl");
        let paths = AppPaths::at(directory.path());
        let server = IpcServer::bind_with_sddl(
            &endpoint(&paths),
            "D:P(A;;GA;;;S-1-5-18)", // LocalSystem only, never the interactive test user.
        )
        .unwrap();
        let error = match connect_stream(&endpoint(&paths)).await {
            Ok(_) => panic!("connection unexpectedly passed the LocalSystem-only ACL"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        drop(server);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unsupported_handshake_version_has_a_clear_error() {
        let directory = TestDirectory::new("version");
        let paths = AppPaths::at(directory.path());
        let server = IpcServer::bind(&paths).unwrap();
        let token = AuthToken::generate().unwrap();
        let server_token = token.clone();
        let task = tokio::spawn(async move {
            let incoming = server.accept().await.unwrap();
            incoming.authenticate(&server_token).await.unwrap_err()
        });
        let mut stream = connect_stream(&endpoint(&paths)).await.unwrap();
        write_frame(
            &mut stream,
            &crate::types::ClientHello {
                protocol_version: 99,
                token: token.to_hex(),
            },
        )
        .await
        .unwrap();
        let response: crate::types::HandshakeResponse =
            crate::frame::read_frame(&mut stream).await.unwrap();
        assert!(matches!(
            response,
            crate::types::HandshakeResponse::Error { error }
                if error.code == crate::ErrorCode::VersionMismatch
        ));
        assert_eq!(task.await.unwrap().kind(), io::ErrorKind::InvalidData);
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("forja-ipc-{label}-{}-{unique}", std::process::id()));
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
