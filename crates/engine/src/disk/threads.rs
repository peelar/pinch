//! What the agent apps themselves say about the folders they created: whether
//! the conversation that owns a worktree is still open.
//!
//! These are the apps' private databases, read through macOS's `sqlite3` in
//! read-only mode. Their schemas can change without notice, so a failed read
//! is reported as unknown and keeps everything, rather than looking like
//! "no thread".

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result};
use pinch_proto::AgentTool;
use serde::Deserialize;

use super::command;

/// Ordered from most to least alive; a folder shared by several threads
/// takes the most alive one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreadState {
    /// The user is still working in it.
    Open,
    Pinned,
    /// The app gives no signal either way (Codex threads that are not archived).
    Quiet,
    Settled,
    Archived,
    Deleted,
}

pub struct ThreadRecord {
    pub path: PathBuf,
    pub state: ThreadState,
}

pub enum Source {
    /// The app is not installed, so it has nothing to say.
    Absent,
    Unreadable(String),
    Read(Vec<ThreadRecord>),
}

pub struct Threads {
    pub t3: Source,
    pub codex: Source,
    /// Repositories T3 has open as projects, where Claude Code may keep
    /// worktrees of its own.
    pub t3_projects: Vec<PathBuf>,
}

/// What the owning app says about one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadFact {
    /// No app records a thread for it.
    None,
    Unknown(String),
    State(ThreadState),
}

impl Threads {
    pub fn load(home: &Path) -> Self {
        let t3_db = home.join(".t3/userdata/statev2.sqlite");
        let (t3, t3_projects) = if t3_db.exists() {
            match read_t3(&t3_db) {
                Ok((records, projects)) => (Source::Read(records), projects),
                Err(e) => (Source::Unreadable(format!("{e:#}")), Vec::new()),
            }
        } else {
            (Source::Absent, Vec::new())
        };
        let codex = match codex_db(&home.join(".codex")) {
            None => Source::Absent,
            Some(db) => match read_codex(&db) {
                Ok(records) => Source::Read(records),
                Err(e) => Source::Unreadable(format!("{e:#}")),
            },
        };
        Self {
            t3,
            codex,
            t3_projects,
        }
    }

    /// Every folder some thread ran in, including ones deleted since.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        [&self.t3, &self.codex]
            .into_iter()
            .flat_map(|source| match source {
                Source::Read(records) => records.iter().map(|r| r.path.as_path()).collect(),
                _ => Vec::new(),
            })
    }

    pub fn fact(&self, tool: Option<AgentTool>, folder: &Path) -> ThreadFact {
        let source = match tool {
            Some(AgentTool::T3Code) => &self.t3,
            Some(AgentTool::Codex) => &self.codex,
            _ => return ThreadFact::None,
        };
        match source {
            Source::Absent => ThreadFact::None,
            Source::Unreadable(why) => ThreadFact::Unknown(why.clone()),
            Source::Read(records) => records
                .iter()
                .filter(|r| r.path.starts_with(folder))
                .map(|r| r.state)
                .min()
                .map_or(ThreadFact::None, ThreadFact::State),
        }
    }
}

fn query(db: &Path, sql: &str) -> Result<Vec<serde_json::Value>> {
    let run = |target: &std::ffi::OsStr| {
        let mut sqlite = Command::new("/usr/bin/sqlite3");
        sqlite.arg("-readonly").arg("-json").arg(target).arg(sql);
        command::stdout(sqlite, Duration::from_secs(15))
    };
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let text = match run(db.as_os_str()) {
        Ok(text) => text,
        // A read-only connection cannot create the shared-memory file a
        // WAL database needs once its app has closed it. Without a `-wal`
        // file there are no pending writes, so reading the file as
        // immutable sees exactly what is committed.
        Err(_) if !Path::new(&wal).exists() => run(immutable_uri(db).as_ref())?,
        Err(e) => return Err(e),
    };
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&text).context("unexpected sqlite3 output")
}

fn immutable_uri(db: &Path) -> String {
    let mut uri = String::from("file:");
    for byte in db.to_string_lossy().bytes() {
        match byte {
            b'%' | b'?' | b'#' | b' ' | 0x80.. => uri.push_str(&format!("%{byte:02X}")),
            _ => uri.push(byte as char),
        }
    }
    uri + "?immutable=1"
}

#[derive(Deserialize)]
struct T3Row {
    path: String,
    settled: Option<String>,
    unsettled: Option<String>,
    archived: Option<String>,
    deleted: Option<String>,
    pinned: Option<String>,
}

fn read_t3(db: &Path) -> Result<(Vec<ThreadRecord>, Vec<PathBuf>)> {
    let rows = query(
        db,
        "select json_extract(payload_json, '$.worktreePath') as path, \
                json_extract(payload_json, '$.settledAt') as settled, \
                json_extract(payload_json, '$.unsettledAt') as unsettled, \
                json_extract(payload_json, '$.archivedAt') as archived, \
                coalesce(json_extract(payload_json, '$.deletedAt'), deleted_at) as deleted, \
                json_extract(payload_json, '$.pinnedAt') as pinned \
         from orchestration_v2_projection_threads where path is not null",
    )
    .context("reading T3 Code threads")?;
    let mut records = Vec::new();
    for row in rows {
        let row: T3Row = serde_json::from_value(row).context("unexpected T3 Code thread")?;
        let state = t3_state(&row);
        records.push(ThreadRecord {
            path: PathBuf::from(row.path),
            state,
        });
    }
    let projects = query(
        db,
        "select workspace_root from projection_projects where deleted_at is null",
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|row| row["workspace_root"].as_str().map(PathBuf::from))
    .collect();
    Ok((records, projects))
}

fn t3_state(row: &T3Row) -> ThreadState {
    if row.deleted.is_some() {
        ThreadState::Deleted
    } else if row.archived.is_some() {
        ThreadState::Archived
    } else if row.pinned.is_some() {
        ThreadState::Pinned
    } else {
        // Both are ISO 8601 timestamps, so they compare as text. Reopening a
        // settled thread records `unsettledAt` after `settledAt`.
        match (&row.settled, &row.unsettled) {
            (Some(settled), Some(unsettled)) if unsettled >= settled => ThreadState::Open,
            (Some(_), _) => ThreadState::Settled,
            (None, _) => ThreadState::Open,
        }
    }
}

/// Codex versions its database file name (`state_5.sqlite`); use the newest.
fn codex_db(codex: &Path) -> Option<PathBuf> {
    std::fs::read_dir(codex)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version: u32 = name
                .strip_prefix("state_")?
                .strip_suffix(".sqlite")?
                .parse()
                .ok()?;
            Some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

fn read_codex(db: &Path) -> Result<Vec<ThreadRecord>> {
    let rows = query(db, "select cwd, archived, is_pinned from threads")
        .context("reading Codex threads")?;
    rows.into_iter()
        .map(|row| {
            let path = row["cwd"].as_str().context("unexpected Codex thread")?;
            let flag = |key: &str| row[key].as_i64().unwrap_or(0) != 0;
            Ok(ThreadRecord {
                path: PathBuf::from(path),
                state: if flag("is_pinned") {
                    ThreadState::Pinned
                } else if flag("archived") {
                    ThreadState::Archived
                } else {
                    ThreadState::Quiet
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(settled: Option<&str>, unsettled: Option<&str>) -> T3Row {
        T3Row {
            path: "/w".into(),
            settled: settled.map(Into::into),
            unsettled: unsettled.map(Into::into),
            archived: None,
            deleted: None,
            pinned: None,
        }
    }

    #[test]
    fn reopened_threads_are_open_again() {
        let early = "2026-11-01T10:00:00.000Z";
        let late = "2026-11-02T10:00:00.000Z";
        assert_eq!(t3_state(&row(None, None)), ThreadState::Open);
        assert_eq!(
            t3_state(&row(Some(late), Some(early))),
            ThreadState::Settled
        );
        assert_eq!(t3_state(&row(Some(early), Some(late))), ThreadState::Open);
    }

    #[test]
    fn a_folder_takes_its_most_alive_thread_and_unreadable_means_unknown() {
        let threads = Threads {
            t3: Source::Read(vec![
                ThreadRecord {
                    path: "/w/a".into(),
                    state: ThreadState::Deleted,
                },
                ThreadRecord {
                    path: "/w/a/sub".into(),
                    state: ThreadState::Open,
                },
            ]),
            codex: Source::Unreadable("schema changed".into()),
            t3_projects: vec![],
        };
        let t3 = Some(AgentTool::T3Code);
        assert_eq!(
            threads.fact(t3, Path::new("/w/a")),
            ThreadFact::State(ThreadState::Open)
        );
        assert_eq!(threads.fact(t3, Path::new("/w/b")), ThreadFact::None);
        assert!(matches!(
            threads.fact(Some(AgentTool::Codex), Path::new("/w/a")),
            ThreadFact::Unknown(_)
        ));
    }
}
