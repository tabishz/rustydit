//! Live hot-exit session (Phase 4): the UI-owned `session.json` in
//! the data directory holding the open tabs (path/name, dirty
//! buffer text for unsaved tabs, primary caret), the active tab,
//! the split pair, and the recent-files list.
//!
//! Format (also documented in README.md):
//!
//! ```json
//! {
//!   "recent_files": ["/abs/path.rs"],
//!   "tabs": [
//!     {"path": "/abs/path.rs", "name": "path.rs",
//!      "contents": null, "caret": 42}
//!   ],
//!   "active_tab": 0,
//!   "split": {"left": 0, "right": 1, "focus_right": true},
//!   "saved_at_unix": 1735689600
//! }
//! ```
//!
//! `contents` is present only for a dirty tab (the full unsaved
//! text); `null` means "reload from `path`". `caret` is the
//! primary caret as a char index. Writes are atomic (temp file +
//! rename). Loading is total: a missing/corrupt file yields an
//! empty session, never a panic. The older shell-written format
//! (`buffers`/`carets`, written by `editor-app` before Phase 4) is
//! still readable: its buffers become tabs and its clean/dirty
//! contents carry over.
//!
//! Division of responsibilities: `editor-app` owns CLI parsing,
//! settings, and seeding the recent-files list; `editor-ui` owns
//! this live tab/session snapshot and writes it (debounced while
//! running and on quit).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum recent-files entries kept (matches `editor-app`).
pub const MAX_RECENT_FILES: usize = 20;

/// One open tab as persisted for hot-exit restore.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveTab {
    /// File path, or `None` for an untitled tab.
    pub path: Option<PathBuf>,
    /// Display name (file name, or `"Untitled"`).
    pub name: String,
    /// Full unsaved text when the tab is dirty; `None` = reload
    /// from `path` on restore.
    pub contents: Option<String>,
    /// Primary caret char index.
    pub caret: usize,
}

/// The split pair (tab indices into `tabs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSplit {
    pub left: usize,
    pub right: usize,
    #[serde(default)]
    pub focus_right: bool,
}

/// The persisted live session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveSession {
    /// Recently opened files, most recent first.
    pub recent_files: Vec<PathBuf>,
    /// Open tabs in tab order.
    pub tabs: Vec<LiveTab>,
    /// Index of the active tab.
    pub active_tab: usize,
    /// Split pair, when a split is open.
    pub split: Option<LiveSplit>,
    /// Sidebar tree visibility; `None` = automatic (open when
    /// a workspace folder is present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_open: Option<bool>,
    /// Sidebar width in logical px; `None` = default width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<f32>,
    /// Workspace folder root (the folder whose tree the
    /// sidebar shows); `None` when no folder was opened.
    /// Persisted so a relaunch rebuilds the tree from the
    /// same root instead of re-deriving it from tab parents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<PathBuf>,
    /// Unix timestamp (seconds) of the last save; 0 = never saved.
    pub saved_at_unix: u64,
    /// Legacy (pre-Phase-4 shell) buffers; read-only compatibility,
    /// folded into `tabs` on load and never written back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) buffers: Vec<LegacyBuffer>,
}

/// The `editor-app` Phase 1-3 buffer shape, for migration only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LegacyBuffer {
    path: Option<PathBuf>,
    contents: Option<String>,
    carets: Vec<usize>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl LiveSession {
    /// Path of the session file inside a data directory.
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join("session.json")
    }

    /// Load the session from `data_dir`; any problem yields an
    /// empty session. Legacy `buffers` entries migrate into
    /// `tabs` when no live tabs are present.
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path_in(data_dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => return Self::default(),
        };
        match serde_json::from_str::<LiveSession>(&text) {
            Ok(mut session) => {
                session.migrate_legacy();
                session.dedup_recents();
                session
            }
            Err(err) => {
                eprintln!(
                    "rustedit: cannot parse {}; starting with empty session: {err}",
                    path.display()
                );
                Self::default()
            }
        }
    }

    fn migrate_legacy(&mut self) {
        if self.tabs.is_empty() && !self.buffers.is_empty() {
            self.tabs = self
                .buffers
                .iter()
                .map(|b| LiveTab {
                    name: b.path.as_deref().and_then(|p| p.file_name()).map_or_else(
                        || "Untitled".to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    ),
                    path: b.path.clone(),
                    contents: b.contents.clone(),
                    caret: b.carets.first().copied().unwrap_or(0),
                })
                .collect();
        }
        self.buffers.clear();
    }

    /// Persist to `data_dir` atomically and stamp the save time.
    pub fn save(&mut self, data_dir: &Path) -> std::io::Result<()> {
        self.saved_at_unix = now_unix();
        self.dedup_recents();
        std::fs::create_dir_all(data_dir)?;
        let path = Self::path_in(data_dir);
        let json = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    fn dedup_recents(&mut self) {
        let mut seen: Vec<PathBuf> = Vec::with_capacity(self.recent_files.len());
        self.recent_files.retain(|p| {
            if seen.contains(p) {
                false
            } else {
                seen.push(p.clone());
                true
            }
        });
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// Move `path` to the front of the recent-files list.
    pub fn touch_recent(&mut self, path: &Path) {
        self.recent_files.retain(|open| open != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// The split pair, validated against the tab list: `Some` only
    /// when both indices are in range and distinct.
    pub fn valid_split(&self) -> Option<LiveSplit> {
        let split = self.split?;
        if split.left != split.right
            && split.left < self.tabs.len()
            && split.right < self.tabs.len()
        {
            Some(split)
        } else {
            None
        }
    }

    /// Active tab index clamped into range.
    pub fn active_index(&self) -> usize {
        if self.tabs.is_empty() {
            0
        } else {
            self.active_tab.min(self.tabs.len() - 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustedit-uisession-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrip_through_disk_preserves_tabs_split_and_recents() {
        let dir = temp_dir("roundtrip");
        let mut session = LiveSession {
            workspace_root: Some(PathBuf::from("/tmp/proj")),
            recent_files: vec![PathBuf::from("/tmp/a.rs"), PathBuf::from("/tmp/b.rs")],
            tabs: vec![
                LiveTab {
                    path: Some(PathBuf::from("/tmp/a.rs")),
                    name: "a.rs".to_string(),
                    contents: Some("unsaved work".to_string()),
                    caret: 3,
                },
                LiveTab {
                    path: None,
                    name: "Untitled".to_string(),
                    contents: None,
                    caret: 0,
                },
            ],
            active_tab: 1,
            split: Some(LiveSplit {
                left: 0,
                right: 1,
                focus_right: true,
            }),
            saved_at_unix: 0,
            ..Default::default()
        };
        session.save(&dir).unwrap();
        let loaded = LiveSession::load(&dir);
        assert_eq!(loaded.tabs, session.tabs);
        assert_eq!(loaded.active_tab, 1);
        assert_eq!(loaded.split, session.split);
        assert_eq!(loaded.recent_files, session.recent_files);
        assert_eq!(loaded.workspace_root, session.workspace_root);
        assert!(loaded.saved_at_unix > 0);
        assert_eq!(loaded.valid_split(), session.split);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_buffers_migrate_to_tabs() {
        let dir = temp_dir("legacy");
        std::fs::write(
            LiveSession::path_in(&dir),
            r#"{"recent_files": ["/tmp/a.rs"],
                "buffers": [{"path": "/tmp/a.rs", "contents": "dirty!", "carets": [4]}],
                "saved_at_unix": 5}"#,
        )
        .unwrap();
        let loaded = LiveSession::load(&dir);
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(loaded.tabs[0].contents.as_deref(), Some("dirty!"));
        assert_eq!(loaded.tabs[0].caret, 4);
        assert_eq!(loaded.tabs[0].name, "a.rs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_or_missing_loads_empty() {
        let dir = temp_dir("corrupt");
        std::fs::write(LiveSession::path_in(&dir), "{nope").unwrap();
        assert_eq!(LiveSession::load(&dir), LiveSession::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            LiveSession::load(Path::new("/nonexistent/rustedit-dir")),
            LiveSession::default()
        );
    }

    #[test]
    fn invalid_split_and_active_are_clamped() {
        let session = LiveSession {
            tabs: vec![LiveTab::default()],
            active_tab: 9,
            split: Some(LiveSplit {
                left: 0,
                right: 5,
                focus_right: false,
            }),
            ..Default::default()
        };
        assert_eq!(session.valid_split(), None);
        assert_eq!(session.active_index(), 0);
    }

    #[test]
    fn recents_dedup_and_cap() {
        let mut session = LiveSession::default();
        session.touch_recent(Path::new("a.rs"));
        session.touch_recent(Path::new("b.rs"));
        session.touch_recent(Path::new("a.rs"));
        assert_eq!(
            session.recent_files,
            vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")]
        );
    }
}
