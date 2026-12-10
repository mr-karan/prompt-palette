//! Single-instance guard over a per-user Unix domain socket.
//!
//! If an instance is already running, a second launch connects to its socket,
//! asks it to close (toggling the palette off), and exits immediately.

#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

pub enum AcquireResult {
    /// We own the single-instance lock; keep this guard alive until exit.
    Primary(InstanceGuard),
    /// Another instance was running and has been signaled to close.
    SignaledExisting,
}

pub struct InstanceGuard {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(unix)]
    listener: Option<UnixListener>,
}

impl InstanceGuard {
    /// Spawn a background thread that invokes `on_toggle` when a second
    /// launch connects to this instance's socket.
    pub fn spawn_listener<F>(&mut self, on_toggle: F)
    where
        F: Fn() + Send + 'static,
    {
        #[cfg(unix)]
        if let Some(listener) = self.listener.take() {
            let _ = std::thread::Builder::new()
                .name("prompt-palette-ipc".into())
                .spawn(move || {
                    for conn in listener.incoming() {
                        if conn.is_ok() {
                            on_toggle();
                            break;
                        }
                    }
                });
        }
        #[cfg(not(unix))]
        let _ = on_toggle;
    }
}

#[cfg(unix)]
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Default per-user socket path under `$XDG_RUNTIME_DIR` (or temp dir).
pub fn default_socket_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR")
        && !runtime_dir.trim().is_empty()
    {
        return PathBuf::from(runtime_dir).join("prompt-palette.sock");
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());
    let safe_user: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    std::env::temp_dir().join(format!("prompt-palette-{safe_user}.sock"))
}

/// Acquire the single-instance socket at `path`.
///
/// If another live instance is listening, sends `"toggle\n"` and returns
/// `AcquireResult::SignaledExisting`. Stale sockets from crashed processes are
/// cleaned up automatically.
pub fn acquire_at(path: PathBuf) -> std::io::Result<AcquireResult> {
    #[cfg(unix)]
    {
        if let Ok(mut stream) = UnixStream::connect(&path) {
            let _ = stream.write_all(b"toggle\n");
            let _ = stream.flush();
            return Ok(AcquireResult::SignaledExisting);
        }
        // No live listener (either missing or stale socket from a crash).
        let _ = std::fs::remove_file(&path);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match UnixListener::bind(&path) {
            Ok(listener) => Ok(AcquireResult::Primary(InstanceGuard {
                path,
                listener: Some(listener),
            })),
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                // Lost a simultaneous startup race; signal the winner.
                if let Ok(mut stream) = UnixStream::connect(&path) {
                    let _ = stream.write_all(b"toggle\n");
                    let _ = stream.flush();
                    return Ok(AcquireResult::SignaledExisting);
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(AcquireResult::Primary(InstanceGuard {}))
    }
}

/// Returns true when CLI flags indicate a Rune headless/non-interactive run
/// (so tests/snapshots/video capture never conflict with a running desktop palette).
pub fn is_headless_invocation<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| {
        matches!(
            arg.as_ref(),
            "--snap"
                | "--tree"
                | "--video"
                | "--strip"
                | "--script"
                | "--list-scenes"
                | "--list-windows"
                | "--trace"
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn second_instance_signals_first_and_stale_socket_recovers() {
        let path = std::env::temp_dir().join(format!(
            "prompt-palette-ipc-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let AcquireResult::Primary(mut guard) = acquire_at(path.clone()).unwrap() else {
            panic!("first acquire should be primary");
        };
        let toggled = Arc::new(AtomicBool::new(false));
        let flag = toggled.clone();
        guard.spawn_listener(move || flag.store(true, Ordering::SeqCst));

        // Second launch signals existing instance instead of starting a duplicate.
        let second = acquire_at(path.clone()).unwrap();
        assert!(matches!(second, AcquireResult::SignaledExisting));

        for _ in 0..50 {
            if toggled.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(toggled.load(Ordering::SeqCst), "first instance should receive toggle");

        drop(guard);
        assert!(!path.exists(), "guard drop should remove socket");

        // Stale file left behind is cleaned up and re-bound cleanly.
        std::fs::write(&path, b"stale").unwrap();
        let recovered = acquire_at(path.clone()).unwrap();
        assert!(matches!(recovered, AcquireResult::Primary(_)));
        drop(recovered);
    }

    #[test]
    fn detects_headless_cli_flags() {
        assert!(is_headless_invocation(["prompt-palette", "--snap", "out.png"]));
        assert!(is_headless_invocation(["prompt-palette", "--scene", "demo", "--video", "a.mp4"]));
        assert!(!is_headless_invocation(["prompt-palette", "--stay"]));
    }
}
