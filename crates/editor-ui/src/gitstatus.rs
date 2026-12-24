//! Git markers (Phase 3): run the system `git` CLI and parse
//! `git status --porcelain=v1 -z` into a path -> status map, plus
//! the current branch for the status bar.
//!
//! The parser ([`parse_porcelain_z`]) is pure and fixture-tested.
//! [`query_git`] is the only process-running part: App calls it
//! synchronously on sidebar open / tab switch. That is deliberate
//! and bounded — `git status` on a local repo is fast, output is
//! capped by repo size the user already opened, and missing
//! git/repo degrades to an empty [`GitInfo`] (silent). Paths in the
//! map are absolutized against the repo top-level (from
//! `rev-parse --show-toplevel`), falling back to the queried root.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One file's git status, collapsed from the porcelain XY pair to
/// the single letter the sidebar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFileStatus {
    /// Worktree or index modified (`M`).
    Modified,
    /// Added to the index (`A`).
    Added,
    /// Deleted (`D` in either column).
    Deleted,
    /// Renamed (`R` in either column).
    Renamed,
    /// Copied (`C` in either column; only with `-C`, still parsed).
    Copied,
    /// Type changed (`T`, e.g. file <-> symlink).
    TypeChanged,
    /// Unmerged / conflicted (`U`, `AA`, `DD`).
    Conflicted,
    /// Untracked (`??`).
    Untracked,
    /// Ignored (`!!`; only reported if `--ignored` is passed —
    /// [`query_git`] does not pass it, the parser still handles it).
    Ignored,
}

impl GitFileStatus {
    /// Sidebar status letter: M / A / D / R / C / T / U / ? / !.
    pub fn letter(self) -> char {
        match self {
            GitFileStatus::Modified => 'M',
            GitFileStatus::Added => 'A',
            GitFileStatus::Deleted => 'D',
            GitFileStatus::Renamed => 'R',
            GitFileStatus::Copied => 'C',
            GitFileStatus::TypeChanged => 'T',
            GitFileStatus::Conflicted => 'U',
            GitFileStatus::Untracked => '?',
            GitFileStatus::Ignored => '!',
        }
    }

    /// Sidebar letter colour as an RGB triple (App converts to its
    /// quad colour type; keeping RGB here stays GUI-free).
    pub fn rgb(self) -> [u8; 3] {
        match self {
            GitFileStatus::Modified => [0xe5, 0xc0, 0x7b],
            GitFileStatus::Added => [0x98, 0xc3, 0x79],
            GitFileStatus::Deleted => [0xe0, 0x6c, 0x75],
            GitFileStatus::Renamed | GitFileStatus::Copied => [0xc6, 0x78, 0xdd],
            GitFileStatus::TypeChanged => [0x56, 0xb6, 0xc2],
            GitFileStatus::Conflicted => [0xe0, 0x6c, 0x75],
            GitFileStatus::Untracked => [0x61, 0xaf, 0xef],
            GitFileStatus::Ignored => [0x7f, 0x84, 0x8e],
        }
    }

    /// Collapses a porcelain XY pair (X = index, Y = worktree) to
    /// one status. Priority: untracked/ignored, conflicted,
    /// deleted, renamed/copied, added, type-changed, modified.
    fn from_xy(x: u8, y: u8) -> Self {
        match (x, y) {
            (b'?', b'?') => GitFileStatus::Untracked,
            (b'!', b'!') => GitFileStatus::Ignored,
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => GitFileStatus::Conflicted,
            (b'D', _) | (_, b'D') => GitFileStatus::Deleted,
            (b'R', _) | (_, b'R') => GitFileStatus::Renamed,
            (b'C', _) | (_, b'C') => GitFileStatus::Copied,
            (b'A', _) | (_, b'A') => GitFileStatus::Added,
            (b'T', _) | (_, b'T') => GitFileStatus::TypeChanged,
            _ => GitFileStatus::Modified,
        }
    }
}

/// Result of one [`query_git`] call. Default = not a repo / no git.
#[derive(Debug, Default)]
pub struct GitInfo {
    /// Repo top-level that status paths were absolutized against
    /// (`None` when not a repo / git missing).
    pub root: Option<PathBuf>,
    /// Current branch short name (`None` outside a repo; a short
    /// commit id like `detached@abc1234` on a detached HEAD).
    pub branch: Option<String>,
    /// Absolute path -> status (changed + untracked files only;
    /// clean files are absent, ignored files never appear).
    pub statuses: HashMap<PathBuf, GitFileStatus>,
}

impl GitInfo {
    /// Status of `path`, if tracked as changed/untracked.
    pub fn status_for(&self, path: &Path) -> Option<GitFileStatus> {
        self.statuses.get(path).copied()
    }
}

/// Parses `git status --porcelain=v1 -z` output (NUL-separated,
/// paths unquoted). Each record is `XY SP path`; rename/copy
/// records are followed by one extra NUL token (the source path,
/// in `-z` order the destination comes first) which is consumed
/// but not stored — the live path carries the status. Returned
/// paths are exactly as git printed them (repo-root relative).
pub fn parse_porcelain_z(output: &[u8]) -> HashMap<PathBuf, GitFileStatus> {
    let mut out = HashMap::new();
    let mut tokens = output.split(|&b| b == 0).peekable();
    while let Some(record) = tokens.next() {
        if record.len() < 4 {
            continue; // trailing empty token / malformed
        }
        let (x, y) = (record[0], record[1]);
        if record[2] != b' ' {
            continue;
        }
        let path = String::from_utf8_lossy(&record[3..]).into_owned();
        if path.is_empty() {
            continue;
        }
        if x == b'R' || x == b'C' || y == b'R' || y == b'C' {
            let _ = tokens.next(); // source path token
        }
        out.insert(PathBuf::from(path), GitFileStatus::from_xy(x, y));
    }
    out
}

/// Best-effort stdout of `git -C root <args>`; `None` on any
/// failure (no git binary, not a repo, non-zero exit).
fn git_output(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if output.status.success() {
        Some(output.stdout)
    } else {
        None
    }
}

/// Queries branch + status for `root` via the system git CLI:
/// `status --porcelain=v1 -z --untracked-files=normal` and
/// `rev-parse --abbrev-ref HEAD` (falling back to a short commit id
/// on a detached HEAD). Synchronous and bounded (see module docs);
/// any failure yields partial/empty info, never an error.
pub fn query_git(root: &Path) -> GitInfo {
    let mut info = GitInfo::default();
    // Repo top-level: porcelain paths are repo-root relative, and
    // the workspace root may be a subdirectory of the repo.
    let base = git_output(root, &["rev-parse", "--show-toplevel"])
        .map(|b| PathBuf::from(String::from_utf8_lossy(&b).trim().to_string()))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| root.to_path_buf());
    info.root = Some(base.clone());

    if let Some(out) = git_output(
        root,
        &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
    ) {
        info.statuses = parse_porcelain_z(&out)
            .into_iter()
            .map(|(rel, st)| (base.join(rel), st))
            .collect();
    }

    let abbrev = git_output(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|out| String::from_utf8_lossy(&out).trim().to_string())
        .filter(|name| !name.is_empty() && name != "HEAD");
    // Unborn branch (fresh `git init`, no commits yet): abbrev-ref
    // fails, but symbolic-ref still names the branch.
    let symbolic = if abbrev.is_none() {
        git_output(root, &["symbolic-ref", "--short", "HEAD"])
            .map(|out| String::from_utf8_lossy(&out).trim().to_string())
            .filter(|name| !name.is_empty())
    } else {
        None
    };
    info.branch = abbrev.or(symbolic).or_else(|| {
        git_output(root, &["rev-parse", "--short", "HEAD"])
            .map(|out| String::from_utf8_lossy(&out).trim().to_string())
            .filter(|sha| !sha.is_empty())
            .map(|sha| format!("detached@{sha}"))
    });
    info
}

/// Parses `git branch --format=%(refname:short)` output (one
/// name per line).
pub fn parse_branch_list(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Local branch names for `root` via the git CLI (empty when not
/// a repo or git is missing).
pub fn list_branches(root: &Path) -> Vec<String> {
    git_output(root, &["branch", "--format=%(refname:short)"])
        .map(|out| parse_branch_list(&out))
        .unwrap_or_default()
}

/// Switches to `name` (`git switch`), creating it first when
/// `create` is set (`git switch -c`). Returns the branch name on
/// success, or the first stderr line / a validation message.
pub fn switch_branch(root: &Path, name: &str, create: bool) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty()
        || name.starts_with('-')
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid branch name '{name}'"));
    }
    let mut args = vec!["switch"];
    if create {
        args.push("-c");
    }
    args.push(name);
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(&args)
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if output.status.success() {
        Ok(name.to_string())
    } else {
        let err = String::from_utf8_lossy(&output.stderr);
        let first = err.lines().next().unwrap_or("git switch failed").trim();
        Err(if first.is_empty() {
            "git switch failed".to_string()
        } else {
            first.to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(records: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for r in records {
            out.extend_from_slice(r.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn parses_xy_codes_and_untracked() {
        let out = z(&[
            " M src/lib.rs",
            "M  staged.rs",
            "A  new.rs",
            " D gone.rs",
            "MM both.rs",
            "?? scratch.rs",
            "T  link.rs",
        ]);
        let map = parse_porcelain_z(&out);
        assert_eq!(map.len(), 7);
        use GitFileStatus::*;
        assert_eq!(map[&PathBuf::from("src/lib.rs")], Modified);
        assert_eq!(map[&PathBuf::from("staged.rs")], Modified);
        assert_eq!(map[&PathBuf::from("new.rs")], Added);
        assert_eq!(map[&PathBuf::from("gone.rs")], Deleted);
        assert_eq!(map[&PathBuf::from("both.rs")], Modified);
        assert_eq!(map[&PathBuf::from("scratch.rs")], Untracked);
        assert_eq!(map[&PathBuf::from("link.rs")], TypeChanged);
    }

    #[test]
    fn parses_rename_z_form() {
        // -z rename: "XY SP dest\0src\0" — dest carries the status,
        // the following source token is consumed, not parsed.
        let out = z(&["R  new_name.rs", "old_name.rs", " M after.rs"]);
        let map = parse_porcelain_z(&out);
        assert_eq!(map[&PathBuf::from("new_name.rs")], GitFileStatus::Renamed);
        assert!(!map.contains_key(&PathBuf::from("old_name.rs")));
        assert_eq!(map[&PathBuf::from("after.rs")], GitFileStatus::Modified);
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn parses_spaces_conflicts_and_ignored() {
        let out = z(&[
            "UU clash.rs",
            "!! ignored.rs",
            " M dir with spaces/file name.rs",
        ]);
        let map = parse_porcelain_z(&out);
        assert_eq!(map[&PathBuf::from("clash.rs")], GitFileStatus::Conflicted);
        assert_eq!(map[&PathBuf::from("ignored.rs")], GitFileStatus::Ignored);
        assert_eq!(
            map[&PathBuf::from("dir with spaces/file name.rs")],
            GitFileStatus::Modified
        );
        assert_eq!(GitFileStatus::Conflicted.letter(), 'U');
        assert_eq!(GitFileStatus::Untracked.letter(), '?');
        assert_eq!(GitFileStatus::Added.letter(), 'A');
        assert_eq!(GitFileStatus::Deleted.letter(), 'D');
    }

    #[test]
    fn empty_and_malformed_output_is_empty() {
        assert!(parse_porcelain_z(b"").is_empty());
        assert!(parse_porcelain_z(b"\0\0").is_empty());
        assert!(parse_porcelain_z(b"X\0ab\0").is_empty());
    }

    #[test]
    fn branch_list_parse_and_switch_roundtrip() {
        assert_eq!(
            parse_branch_list(b"main\nfeature/x\n\n  dev  \n"),
            vec![
                "main".to_string(),
                "feature/x".to_string(),
                "dev".to_string()
            ]
        );
        assert!(parse_branch_list(b"").is_empty());
        // Invalid names are rejected before git runs.
        let dir = std::env::temp_dir();
        assert!(switch_branch(&dir, "-evil", true).is_err());
        assert!(switch_branch(&dir, "has space", true).is_err());
        assert!(switch_branch(&dir, "  ", false).is_err());

        let dir = std::env::temp_dir().join(format!(
            "rustedit-gitstatus-branches-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| Command::new("git").arg("-C").arg(&dir).args(args).output();
        let cleanup = |dir: &Path| {
            let _ = std::fs::remove_dir_all(dir);
        };
        match run(&["init", "-q"]) {
            Ok(o) if o.status.success() => {}
            _ => {
                cleanup(&dir);
                return; // no git: parse/validation cases above still covered
            }
        }
        assert!(
            run(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ])
            .unwrap()
            .status
            .success()
        );
        let branches = list_branches(&dir);
        assert_eq!(branches.len(), 1, "{branches:?}");
        let first = branches[0].clone();
        assert_eq!(
            switch_branch(&dir, "feature/test", true).unwrap(),
            "feature/test"
        );
        let branches = list_branches(&dir);
        assert!(
            branches.contains(&"feature/test".to_string()),
            "{branches:?}"
        );
        assert_eq!(query_git(&dir).branch.as_deref(), Some("feature/test"));
        assert_eq!(switch_branch(&dir, &first, false).unwrap(), first);
        assert_eq!(query_git(&dir).branch.as_deref(), Some(first.as_str()));
        cleanup(&dir);
    }

    #[test]
    fn query_git_non_repo_degrades_silently() {
        let dir =
            std::env::temp_dir().join(format!("rustedit-gitstatus-nonrepo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = query_git(&dir);
        assert!(info.branch.is_none());
        assert!(info.statuses.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_git_real_repo_add_and_untracked() {
        let dir =
            std::env::temp_dir().join(format!("rustedit-gitstatus-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cleanup = |dir: &Path| {
            let _ = std::fs::remove_dir_all(dir);
        };
        let run = |args: &[&str]| Command::new("git").arg("-C").arg(&dir).args(args).output();
        match run(&["init", "-q"]) {
            Ok(o) if o.status.success() => {}
            _ => {
                cleanup(&dir);
                return; // no git in this environment: degrade case covered above
            }
        }
        std::fs::write(dir.join("added.rs"), "fn a() {}\n").unwrap();
        std::fs::write(dir.join("loose.rs"), "fn b() {}\n").unwrap();
        assert!(run(&["add", "added.rs"]).unwrap().status.success());
        let info = query_git(&dir);
        assert!(info.branch.is_some(), "branch missing: {info:?}");
        let added = dir.join("added.rs");
        let loose = dir.join("loose.rs");
        // Keys may be canonical (/private symlink on macOS) — match
        // by file name if the exact absolutized path differs.
        let by_name = |name: &str| {
            info.statuses
                .iter()
                .find(|(p, _)| p.file_name().is_some_and(|f| f == name))
                .map(|(_, s)| *s)
        };
        assert_eq!(
            info.status_for(&added).or_else(|| by_name("added.rs")),
            Some(GitFileStatus::Added),
            "{:?}",
            info.statuses
        );
        assert_eq!(
            info.status_for(&loose).or_else(|| by_name("loose.rs")),
            Some(GitFileStatus::Untracked),
            "{:?}",
            info.statuses
        );
        cleanup(&dir);
    }
}
