//! Versioned, authenticated IPC over a per-user Windows named pipe.

mod auth;
mod client;
mod frame;
mod security;
mod server;
mod types;

pub use auth::AuthToken;
pub use client::IpcClient;
pub use server::{IncomingConnection, IpcConnection, IpcServer};
pub use types::{
    Command, DaemonMetrics, ErrorCode, ErrorInfo, PROTOCOL_VERSION, PendingPermission,
    PermissionOption, Request, Response, ResponseBody, ResponsePayload, SetupReason, SetupStatus,
    ToolCheck,
};

/// Maximum serialized frame size, including handshake and error payloads.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
