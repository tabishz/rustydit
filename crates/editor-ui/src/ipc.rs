//! Single-instance IPC: a short-lived `rustydit <files>` invocation
//! forwards its paths over a Unix socket in the data directory to
//! the already-running primary window, which opens them as tabs
//! (see `app.rs` `open_paths_from_ipc`). When nothing is listening
//! the caller launches a fresh window instead. Folder arguments
//! never travel this socket — the shell routes those to a new
//! window process — but the receiving side handles them
//! defensively anyway.
//!
//! Wire format: one JSON object per connection,
//! `{"paths": ["<abs path>", ...]}`, newline-terminated. An empty
//! `paths` list is a focus-only request (bare `rustydit`).

use std::path::{Component, Path, PathBuf};

/// Socket file name inside the data directory.
pub const SOCKET_NAME: &str = "ipc.sock";
/// Upper bound on one forwarded request (paths are short; this is
/// only a guard against a runaway peer).
const MAX_MESSAGE_BYTES: u64 = 1 << 20;

/// The socket a primary instance listens on for `data_dir`.
pub fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SOCKET_NAME)
}

/// One forwarded open request.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct IpcRequest {
    paths: Vec<PathBuf>,
}

/// Whether a primary instance is currently accepting connections
/// on `data_dir`'s socket. A stale socket file from a dead process
/// refuses the connection and correctly reports `false`.
#[cfg(unix)]
pub fn is_primary_running(data_dir: &Path) -> bool {
    use std::os::unix::net::UnixStream;
    UnixStream::connect(socket_path(data_dir)).is_ok()
}

#[cfg(not(unix))]
pub fn is_primary_running(_data_dir: &Path) -> bool {
    false
}

/// Sends `paths` (already absolutized) to the running primary
/// instance. Returns whether the request was written.
#[cfg(unix)]
pub fn forward_paths(data_dir: &Path, paths: &[PathBuf]) -> bool {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let mut stream = match UnixStream::connect(socket_path(data_dir)) {
        Ok(stream) => stream,
        Err(_) => return false,
    };
    let mut text = match serde_json::to_string(&IpcRequest {
        paths: paths.to_vec(),
    }) {
        Ok(text) => text,
        Err(_) => return false,
    };
    text.push('\n');
    if stream.write_all(text.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
    true
}

#[cfg(not(unix))]
pub fn forward_paths(_data_dir: &Path, _paths: &[PathBuf]) -> bool {
    false
}

/// Starts the accept loop for the primary instance on its own
/// thread; each received request invokes `on_open` with the
/// forwarded paths. Returns `None` when another primary is
/// already listening (or the socket cannot be bound) — the caller
/// then simply runs without IPC. A stale socket file left by a
/// crashed instance is removed before binding.
#[cfg(unix)]
pub fn start_listener<F>(data_dir: &Path, on_open: F) -> Option<std::thread::JoinHandle<()>>
where
    F: Fn(Vec<PathBuf>) + Send + 'static,
{
    use std::io::Read;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    let path = socket_path(data_dir);
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return None; // another primary owns this socket
        }
        let _ = std::fs::remove_file(&path); // stale socket from a dead process
    }
    let listener = UnixListener::bind(&path).ok()?;
    std::thread::Builder::new()
        .name("rustydit-ipc".to_string())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = String::new();
                if stream
                    .by_ref()
                    .take(MAX_MESSAGE_BYTES)
                    .read_to_string(&mut buf)
                    .is_err()
                {
                    continue;
                }
                if let Ok(request) = serde_json::from_str::<IpcRequest>(&buf) {
                    on_open(request.paths);
                }
            }
        })
        .ok()
}

#[cfg(not(unix))]
pub fn start_listener<F>(_data_dir: &Path, _on_open: F) -> Option<std::thread::JoinHandle<()>>
where
    F: Fn(Vec<PathBuf>) + Send + 'static,
{
    None
}

/// Makes every path absolute against `cwd` (the forwarder's working
/// directory is the user's terminal directory, which the receiving
/// window does not share) and lexically normalizes `.`/`..`
/// components. Existence is not required — a not-yet-created file
/// is still a legitimate open target.
pub fn absolutize_paths(paths: &[PathBuf], cwd: &Path) -> Vec<PathBuf> {
    paths.iter().map(|p| absolutize_path(p, cwd)).collect()
}

/// Absolutizes and normalizes one path; see [`absolutize_paths`].
pub fn absolutize_path(path: &Path, cwd: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            Component::Normal(_) | Component::Prefix(_) => out.push(component.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_data_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustydit-ipc-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn absolutize_resolves_relative_and_dotdot() {
        let cwd = Path::new("/home/user/proj");
        assert_eq!(
            absolutize_path(Path::new("src/main.rs"), cwd),
            PathBuf::from("/home/user/proj/src/main.rs")
        );
        assert_eq!(
            absolutize_path(Path::new("./a/../b.txt"), cwd),
            PathBuf::from("/home/user/proj/b.txt")
        );
        assert_eq!(
            absolutize_path(Path::new("/abs/x.rs"), cwd),
            PathBuf::from("/abs/x.rs")
        );
        assert_eq!(
            absolutize_path(Path::new("."), cwd),
            PathBuf::from("/home/user/proj")
        );
        assert_eq!(
            absolutize_paths(&[PathBuf::from("a.rs"), PathBuf::from("/b.rs")], cwd),
            vec![
                PathBuf::from("/home/user/proj/a.rs"),
                PathBuf::from("/b.rs")
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn forward_round_trips_through_listener() {
        use std::sync::mpsc;
        let dir = temp_data_dir("roundtrip");
        assert!(!is_primary_running(&dir), "no listener yet");
        let (tx, rx) = mpsc::channel();
        let handle = start_listener(&dir, move |paths| {
            let _ = tx.send(paths);
        })
        .expect("listener binds");
        assert!(is_primary_running(&dir), "listener answers probes");
        let sent = vec![PathBuf::from("/tmp/one.rs"), PathBuf::from("/tmp/two.md")];
        assert!(forward_paths(&dir, &sent));
        let received = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("listener delivers the forwarded paths");
        assert_eq!(received, sent);
        drop(handle);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn second_listener_refused_and_stale_socket_replaced() {
        let dir = temp_data_dir("stale");
        // A regular file squatting on the socket path is stale junk:
        // the listener replaces it.
        std::fs::write(socket_path(&dir), "junk").unwrap();
        let first = start_listener(&dir, |_| {}).expect("stale file replaced by bind");
        // A second primary on the same data dir does not steal the socket.
        assert!(start_listener(&dir, |_| {}).is_none());
        drop(first);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
