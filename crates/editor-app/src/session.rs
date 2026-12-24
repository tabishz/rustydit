//! Session persistence: recent files plus the open buffers needed for
//! hot-exit restore (PLAN.md Phase 2, shell-level plumbing lands now so
//! the UI layer has a stable format to fill in).
//!
//! The on-disk format (`session.json` in the data directory) is:
//!
//! ```json
//! {
//!   "recent_files": ["/abs/or/relative/path.rs"],
//!   "buffers": [
//!     {"path": "/path/file.rs", "contents": null, "carets": [42]}
//!   ],
//!   "saved_at_unix": 1735689600
//! }
//! ```
//!
//! `contents` is `Some` only for a dirty/unsaved buffer; `null` means
//! "reload from `path` on restore". `carets` are char indices (the
//! editor-core coordinate space), primary caret first.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum number of entries kept in the recent-files list.
pub const MAX_RECENT_FILES: usize = 20;
/// Default autosave cadence for the background session saver.
pub const DEFAULT_AUTOSAVE_INTERVAL: Duration = Duration::from_secs(5);

/// One open buffer as persisted for restore.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionBuffer {
    /// Absolute or relative path, or `None` for an untitled buffer.
    pub path: Option<PathBuf>,
    /// Unsaved contents, when the buffer is dirty. `None` = clean,
    /// reload from `path` on restore.
    pub contents: Option<String>,
    /// Caret char-indices, primary first.
    pub carets: Vec<usize>,
}

/// The persisted session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// Recently opened files, most recent first.
    pub recent_files: Vec<PathBuf>,
    /// Currently open buffers, in tab order.
    pub buffers: Vec<SessionBuffer>,
    /// Unix timestamp (seconds) of the last save; 0 = never saved.
    pub saved_at_unix: u64,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Session {
    /// Path of the session file inside a data directory.
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join("session.json")
    }

    /// Load the session from `data_dir`; any problem (missing file, bad
    /// JSON) yields an empty session rather than an error, so a corrupt
    /// session file can never block startup.
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path_in(data_dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => return Session::default(),
        };
        match serde_json::from_str::<Session>(&text) {
            Ok(mut session) => {
                session.dedup_recents();
                session
            }
            Err(err) => {
                eprintln!(
                    "rustedit: cannot parse {}; starting with empty session: {err}",
                    path.display()
                );
                Session::default()
            }
        }
    }

    /// Persist the session to `data_dir` atomically and stamp it.
    pub fn save(&mut self, data_dir: &Path) -> std::io::Result<()> {
        self.saved_at_unix = now_unix();
        self.dedup_recents();
        std::fs::create_dir_all(data_dir)?;
        crate::write_json_atomic(&Self::path_in(data_dir), self)
    }

    fn dedup_recents(&mut self) {
        let mut seen: Vec<PathBuf> = Vec::with_capacity(self.recent_files.len());
        self.recent_files.retain(|path| {
            if seen.contains(path) {
                false
            } else {
                seen.push(path.clone());
                true
            }
        });
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// Record a file as opened: it becomes the most recent file and,
    /// if not already open, joins the open-buffer list (clean).
    pub fn record_open(&mut self, path: &Path) {
        self.touch_recent(path);
        let already_open = self
            .buffers
            .iter()
            .any(|buffer| buffer.path.as_deref() == Some(path));
        if !already_open {
            self.buffers.push(SessionBuffer {
                path: Some(path.to_path_buf()),
                contents: None,
                carets: Vec::new(),
            });
        }
    }

    /// Move `path` to the front of the recent-files list.
    pub fn touch_recent(&mut self, path: &Path) {
        self.recent_files.retain(|open| open != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// Record the live state of one buffer (used by the future UI
    /// integration: dirty contents + carets for hot-exit restore).
    /// `contents: None` marks the buffer clean (reload from disk).
    pub fn upsert_buffer(
        &mut self,
        path: Option<&Path>,
        contents: Option<String>,
        carets: Vec<usize>,
    ) {
        if let Some(existing) = self
            .buffers
            .iter_mut()
            .find(|buffer| buffer.path.as_deref() == path)
        {
            existing.contents = contents;
            existing.carets = carets;
        } else {
            self.buffers.push(SessionBuffer {
                path: path.map(Path::to_path_buf),
                contents,
                carets,
            });
        }
    }
}

/// Background saver: owns the data directory and a channel; each
/// [`Session`] sent to it is written out, and the latest snapshot is
/// flushed once more when the channel closes.
///
/// This is the timer/exit path available *without* UI hooks: the shell
/// sends its launch-time snapshot immediately and on exit. Once
/// `editor-ui` accepts a launch context (see the crate docs in
/// `lib.rs`), the UI sends a fresh snapshot whenever buffers change
/// and this same thread provides the periodic + final flush.
pub struct AutosaveHandle {
    sender: Option<Sender<Session>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl AutosaveHandle {
    /// Spawn the saver thread for `data_dir`, ticking at `interval`
    /// (the tick flushes the newest snapshot if one arrived).
    pub fn spawn(data_dir: PathBuf, interval: Duration) -> Self {
        let (sender, receiver) = channel::<Session>();
        let join = std::thread::spawn(move || autosave_loop(receiver, data_dir, interval));
        AutosaveHandle {
            sender: Some(sender),
            join: Some(join),
        }
    }

    /// A cloneable sender for snapshots (share with the UI layer later).
    pub fn sender(&self) -> Option<Sender<Session>> {
        self.sender.clone()
    }

    /// Stop the saver, flushing the latest snapshot, and join it.
    pub fn stop(&mut self) {
        self.sender = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for AutosaveHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn autosave_loop(receiver: Receiver<Session>, data_dir: PathBuf, interval: Duration) {
    let mut latest: Option<Session> = None;
    loop {
        match receiver.recv_timeout(interval) {
            Ok(session) => latest = Some(session),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(session) = &mut latest {
                    if let Err(err) = session.save(&data_dir) {
                        eprintln!(
                            "rustedit: autosave to {} failed: {err}",
                            Session::path_in(&data_dir).display()
                        );
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(session) = &mut latest {
        if let Err(err) = session.save(&data_dir) {
            eprintln!(
                "rustedit: final session save to {} failed: {err}",
                Session::path_in(&data_dir).display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustedit-session-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn recent_files_dedup_move_to_front_and_cap() {
        let mut session = Session::default();
        session.touch_recent(Path::new("a.rs"));
        session.touch_recent(Path::new("b.rs"));
        session.touch_recent(Path::new("a.rs"));
        assert_eq!(
            session.recent_files,
            vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")]
        );
        for i in 0..(MAX_RECENT_FILES + 5) {
            session.touch_recent(&PathBuf::from(format!("f{i}.txt")));
        }
        assert_eq!(session.recent_files.len(), MAX_RECENT_FILES);
        assert_eq!(session.recent_files[0], PathBuf::from("f24.txt"));
    }

    #[test]
    fn record_open_adds_buffer_once() {
        let mut session = Session::default();
        session.record_open(Path::new("a.rs"));
        session.record_open(Path::new("a.rs"));
        session.record_open(Path::new("b.rs"));
        assert_eq!(session.buffers.len(), 2);
        assert_eq!(session.buffers[0].path, Some(PathBuf::from("a.rs")));
        assert_eq!(session.buffers[0].contents, None);
    }

    #[test]
    fn dirty_buffer_and_carets_roundtrip_through_disk() {
        let dir = temp_dir("roundtrip");
        let mut session = Session::default();
        session.record_open(Path::new("a.rs"));
        session.upsert_buffer(
            Some(Path::new("a.rs")),
            Some("unsaved work".to_owned()),
            vec![3, 7],
        );
        session.save(&dir).unwrap();
        let loaded = Session::load(&dir);
        assert_eq!(loaded, session);
        assert!(loaded.saved_at_unix > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_session_loads_empty() {
        let dir = temp_dir("corrupt");
        std::fs::write(Session::path_in(&dir), "{nope").unwrap();
        assert_eq!(Session::load(&dir), Session::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autosave_thread_flushes_on_stop() {
        let dir = temp_dir("autosave");
        let mut handle = AutosaveHandle::spawn(dir.clone(), Duration::from_millis(10));
        let mut session = Session::default();
        session.record_open(Path::new("kept.rs"));
        handle.sender().unwrap().send(session).unwrap();
        handle.stop();
        let loaded = Session::load(&dir);
        assert_eq!(loaded.recent_files, vec![PathBuf::from("kept.rs")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
