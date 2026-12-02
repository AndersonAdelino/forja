//! Shared constants for the Genesis foundation.

/// Product version shared by the daemon and desktop application.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_tracks_the_workspace_package() {
        assert_eq!(VERSION, "0.0.1");
    }
}
