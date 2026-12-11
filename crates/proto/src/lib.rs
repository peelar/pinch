//! Types shared by the engine and its clients (CLI, UI), and the RPC messages
//! they exchange over the engine's Unix socket as newline-delimited JSON.
//! One request per connection: the client writes a line, the engine answers
//! with a line and closes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Bumped on any breaking change to [`Request`] or [`Response`]; clients and
/// the engine refuse to talk across versions.
pub const PROTOCOL_VERSION: u32 = 12;

/// Stable id of a managed process, assigned by the engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessId(pub String);

/// What launched the process, inferred from its command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    Pnpm,
    Npm,
    Yarn,
    Bun,
    Node,
    Python,
    Cargo,
    Other(String),
}

impl ProcessKind {
    /// Infer the kind from an executable name (`pnpm`, `/usr/bin/python3`, …).
    pub fn from_exe(exe: &str) -> Self {
        let base = exe.rsplit('/').next().unwrap_or(exe);
        match base.to_ascii_lowercase().as_str() {
            "pnpm" | "pnpx" => Self::Pnpm,
            "npm" | "npx" => Self::Npm,
            "yarn" => Self::Yarn,
            "bun" | "bunx" => Self::Bun,
            "node" | "deno" => Self::Node,
            "cargo" => Self::Cargo,
            b if b.starts_with("python") || b == "uv" || b == "uvicorn" => Self::Python,
            _ => Self::Other(base.to_string()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Pnpm => "pnpm",
            Self::Npm => "npm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
            Self::Node => "node",
            Self::Python => "python",
            Self::Cargo => "cargo",
            Self::Other(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum Status {
    Running,
    /// Several staleness signals agree; a decision is pending.
    Stale,
    Exited {
        code: Option<i32>,
    },
}

impl Status {
    pub fn is_alive(&self) -> bool {
        !matches!(self, Self::Exited { .. })
    }
}

/// Who started the process; managed ones have logs, unmanaged ones were
/// discovered listening on a port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Managed,
    Unmanaged,
}

/// Explicit attribution supplied by the caller, never inferred from runtime names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    ClaudeCode,
    Codex,
    Cursor,
    GeminiCli,
    Copilot,
    #[serde(rename = "opencode")]
    OpenCode,
    Zeron,
    Terminal,
}

impl Harness {
    pub const VALUES: &'static [&'static str] = &[
        "claude-code",
        "codex",
        "cursor",
        "gemini-cli",
        "copilot",
        "opencode",
        "zeron",
        "terminal",
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::GeminiCli => "Gemini CLI",
            Self::Copilot => "Copilot",
            Self::OpenCode => "OpenCode",
            Self::Zeron => "Zeron",
            Self::Terminal => "Terminal",
        }
    }
}

impl std::str::FromStr for Harness {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "cursor" => Ok(Self::Cursor),
            "gemini-cli" => Ok(Self::GeminiCli),
            "copilot" => Ok(Self::Copilot),
            "opencode" => Ok(Self::OpenCode),
            "zeron" => Ok(Self::Zeron),
            "terminal" => Ok(Self::Terminal),
            _ => Err(format!(
                "unknown harness '{value}'; use {}",
                Self::VALUES.join(", ")
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AgentMetadata {
    pub harness: Harness,
    pub thread_id: Option<String>,
    pub agent_id: Option<String>,
}

/// Full paths and IDs form the key so identically named worktrees cannot merge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProcessGroup {
    pub agent: Option<AgentMetadata>,
    pub workspace: String,
    pub branch: Option<String>,
}

impl ProcessGroup {
    pub fn label(&self) -> String {
        let mut parts = vec![
            self.agent
                .as_ref()
                .map_or("Unattributed", |a| a.harness.label())
                .to_string(),
            self.workspace.clone(),
        ];
        if let Some(branch) = &self.branch {
            parts.push(branch.clone());
        }
        if let Some(agent) = &self.agent {
            if let Some(thread) = &agent.thread_id {
                parts.push(format!("thread {thread}"));
            }
            if let Some(id) = &agent.agent_id {
                parts.push(format!("agent {id}"));
            }
        }
        parts.join(" · ")
    }
}

impl ProcessInfo {
    pub fn group(&self) -> ProcessGroup {
        ProcessGroup {
            agent: self.agent.clone(),
            workspace: self.repo.clone().unwrap_or_else(|| self.cwd.clone()),
            branch: self.branch.clone(),
        }
    }
}

/// A bundle directly in `/Applications` or `~/Applications`.
pub fn is_installed_app(path: &str) -> bool {
    let path = std::path::Path::new(path);
    path.extension().is_some_and(|ext| ext == "app")
        && path.parent().is_some_and(|parent| {
            parent == std::path::Path::new("/Applications")
                || std::env::var_os("HOME").is_some_and(|home| {
                    parent == std::path::PathBuf::from(home).join("Applications")
                })
        })
}

/// `/Applications/Raycast.app` → `Raycast`.
pub fn app_name(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".app").unwrap_or(file)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessInfo {
    #[serde(default)]
    pub agent: Option<AgentMetadata>,
    pub id: ProcessId,
    pub name: String,
    pub kind: ProcessKind,
    pub origin: Origin,
    /// A discovered process that is expected: run by its `app`, or marked
    /// until it exits.
    #[serde(default)]
    pub recognized: bool,
    pub status: Status,
    pub command: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub executable: Option<String>,
    /// App bundle containing the executable or a command-line path.
    #[serde(default)]
    pub app_bundle: Option<String>,
    /// Nearest ancestor app, distinct from the app containing this executable.
    #[serde(default)]
    pub launcher_app: Option<String>,
    /// Installed app that runs this discovered server itself: the executable
    /// is inside the app, or the app is its direct parent. Such servers are
    /// expected and listed under the app.
    #[serde(default)]
    pub app: Option<String>,
    /// Repository root the process belongs to; the scope of `ensure`.
    pub repo: Option<String>,
    /// Main checkout shared by all worktrees of `repo`.
    #[serde(default)]
    pub project: Option<String>,
    pub branch: Option<String>,
    pub owner: Option<String>,
    pub pid: Option<u32>,
    pub ports: Vec<u16>,
    pub started_at_ms: u64,
    /// Last time the process wrote to its log (managed processes only).
    pub last_output_ms: Option<u64>,
    pub log_path: Option<String>,
    pub metrics: Option<Metrics>,
    /// Runs to completion, such as a test suite, instead of serving a port.
    #[serde(default)]
    pub job: bool,
    /// Highest CPU and memory seen in each sample while it ran.
    #[serde(default)]
    pub peak: Option<Metrics>,
    /// When the engine saw it exit on its own.
    #[serde(default)]
    pub ended_at_ms: Option<u64>,
}

/// The latest completed run of a job in one project, kept so agents can
/// estimate what another run will cost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRun {
    pub project: String,
    pub name: String,
    pub command: Vec<String>,
    pub peak: Metrics,
    pub duration_ms: u64,
    pub exit_code: i32,
    pub finished_at_ms: u64,
}

/// Summed over the whole process tree (e.g. pnpm → node).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Metrics {
    pub cpu_percent: f32,
    /// Memory as Activity Monitor reports it, like [`AppUsage::memory_bytes`].
    #[serde(alias = "rss_bytes")]
    pub memory_bytes: u64,
}

/// Cached whole-computer counters, sampled by the engine independently of clients.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct SystemMetrics {
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    pub swap_used_bytes: u64,
    pub sampled_at_ms: u64,
    /// The kernel's own verdict on memory; `None` where the platform has none.
    #[serde(default)]
    pub memory_pressure: Option<MemoryPressure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
}

/// Whole-computer usage of one app (all its helper processes), one instance
/// of an app that runs several, or all processes sharing a name, sampled with
/// the system metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppUsage {
    pub name: String,
    /// Outermost `.app` bundle when the processes belong to one.
    pub app_bundle: Option<String>,
    /// How Pinch may close it; `None` when it must not offer to.
    pub close: Option<Close>,
    /// Whose instance this is, when an app also runs automated instances.
    pub instance: Option<Instance>,
    pub process_count: u32,
    /// Sum over processes, Activity Monitor style: 100% is one full core.
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

/// One command and everything it started, found by watching processes:
/// a process group, plus groups its processes detached (such as a test
/// runner's web server). Whoever started it, the user can stop it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workload {
    /// `w:<process group>:<start time>`; changes when the group is reused.
    pub id: String,
    pub name: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub repo: Option<String>,
    /// Main checkout shared by all worktrees of `repo`.
    #[serde(default)]
    pub project: Option<String>,
    pub branch: Option<String>,
    /// The agent or app it ran under, when Pinch saw that.
    pub started_by: Option<String>,
    /// Set when it was started through Pinch.
    pub process: Option<ProcessId>,
    pub process_count: u32,
    /// Sum over processes, Activity Monitor style: 100% is one full core.
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub started_at_ms: u64,
}

impl Workload {
    /// `pinch@main` or the working directory's last component.
    pub fn place(&self) -> Option<String> {
        let dir = self
            .project
            .as_deref()
            .or(self.repo.as_deref())
            .unwrap_or(&self.cwd);
        let name = dir.rsplit('/').find(|part| !part.is_empty())?;
        Some(match &self.branch {
            Some(branch) => format!("{name}@{branch}"),
            None => name.to_string(),
        })
    }
}

/// The Mac is struggling: the kernel reports memory pressure, or the CPU
/// has stayed near full for a while. Short spikes don't count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Strain {
    pub since_ms: u64,
    pub cause: StrainCause,
    /// Memory pressure is critical.
    pub critical: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrainCause {
    Memory,
    Cpu,
}

/// A workload the user stopped, kept so agents learn why their command ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoppedWorkload {
    pub workload: Workload,
    pub stopped_at_ms: u64,
    /// What was straining the Mac when the user stopped it.
    pub strain: Option<StrainCause>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Close {
    /// Ask the app's main process to quit the normal way, as the Dock does.
    Quit { pid: u32 },
    /// Send SIGTERM to this process; its helpers exit with it.
    Terminate { pid: u32, started_at_s: u64 },
}

impl Close {
    pub fn pid(self) -> u32 {
        match self {
            Self::Quit { pid } | Self::Terminate { pid, .. } => pid,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Instance {
    /// The one the user opened.
    Yours,
    /// Driven by automation, such as an agent's browser.
    Automated { launched_by: Option<String> },
}

impl Instance {
    pub fn label(&self) -> String {
        match self {
            Self::Yours => "yours".into(),
            Self::Automated {
                launched_by: Some(by),
            } => format!("agent's browser · started by {by}"),
            Self::Automated { launched_by: None } => "agent's browser".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStatus {
    #[default]
    Unavailable,
    NotDetermined,
    Disabled,
    Enabled,
}

/// Choices made in Configuration that the engine keeps and agents read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The user lets agents hold back a job until other agents' jobs finish.
    /// Off, agents start jobs as soon as they need them.
    #[serde(default)]
    pub agents_wait_for_jobs: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub enabled: bool,
    pub can_check: bool,
    pub automatic_checks: bool,
    pub available_version: Option<String>,
}

/// Something the engine wants a human to confirm, shown as a notification,
/// in the UI's inbox, and in `pinch inbox`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub process: ProcessId,
    pub process_name: String,
    pub reason: String,
    pub created_at_ms: u64,
    /// Last observed activity; older persisted decisions may not include it.
    #[serde(default)]
    pub quiet_since_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionAnswer {
    Kill,
    /// Keep running and don't ask about this process again.
    Keep,
}

/// The agent tool that created a folder on disk, judged by where it lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentTool {
    T3Code,
    Codex,
    ClaudeCode,
    Conductor,
    Cursor,
    Grok,
    Sculptor,
    VibeKanban,
}

impl AgentTool {
    pub fn label(self) -> &'static str {
        match self {
            Self::T3Code => "T3 Code",
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::Conductor => "Conductor",
            Self::Cursor => "Cursor",
            Self::Grok => "Grok",
            Self::Sculptor => "Sculptor",
            Self::VibeKanban => "Vibe Kanban",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftoverKind {
    /// A git worktree an agent checked out.
    Worktree,
    /// An agent's working folder that is not a git checkout, such as a
    /// project-less chat's scratch folder or a session's temporary folder.
    Folder,
    /// A stopped Docker Compose container started from an agent's folder.
    Container,
}

/// Something agents left on disk, and whether Pinch can safely delete it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Leftover {
    /// Stable across scans: the path, or the container's id.
    pub id: String,
    pub kind: LeftoverKind,
    pub tool: Option<AgentTool>,
    /// Folder path, or the container's name.
    pub path: String,
    /// Main checkout a worktree belongs to; for a container or a session's
    /// temporary folder, the folder it was started from.
    pub project: Option<String>,
    pub branch: Option<String>,
    /// Space removing it would free; `None` until measured. Files hard-linked
    /// from elsewhere, such as pnpm's store, count only when every link is
    /// inside it.
    pub freeable_bytes: Option<u64>,
    pub modified_ms: Option<u64>,
    pub deletable: bool,
    /// Why it can go, or why Pinch keeps it; the first is the headline.
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskReport {
    /// When the last scan finished; `None` before the first one.
    pub scanned_at_ms: Option<u64>,
    pub scanning: bool,
    pub leftovers: Vec<Leftover>,
    /// Sources that could not be read, such as a stopped Docker engine.
    pub notes: Vec<String>,
}

impl DiskReport {
    pub fn summary(&self) -> DiskSummary {
        let deletable = self.leftovers.iter().filter(|l| l.deletable);
        DiskSummary {
            scanned_at_ms: self.scanned_at_ms,
            scanning: self.scanning,
            deletable_count: deletable.clone().count() as u32,
            deletable_bytes: deletable.filter_map(|l| l.freeable_bytes).sum(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSummary {
    pub scanned_at_ms: Option<u64>,
    pub scanning: bool,
    pub deletable_count: u32,
    pub deletable_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Deletion {
    pub id: String,
    /// What happened, or why it was left alone.
    pub result: Result<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spawn {
    pub agent: AgentMetadata,
    pub name: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub owner: Option<String>,
    /// Runs to completion instead of serving a port.
    #[serde(default)]
    pub job: bool,
    /// The caller's environment: the engine runs under launchd or a bare
    /// shell, so it can't rely on its own PATH.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Request {
    Hello {
        version: u32,
    },
    /// Start unless an equivalent process is already running in this repo.
    Ensure(Spawn),
    Run(Spawn),
    /// Processes and pending decisions in one round trip.
    Snapshot,
    CheckForUpdates,
    SetAutomaticUpdateChecks {
        enabled: bool,
    },
    SetSettings {
        settings: Settings,
    },
    /// Stop by name, id, or port number.
    Stop {
        name: String,
    },
    /// Explicitly confirmed termination of one discovered PID, never its group.
    StopDiscovered {
        process: Box<ProcessInfo>,
    },
    /// Close a process from the usage list that Pinch offers to terminate.
    TerminateApp {
        pid: u32,
        started_at_s: u64,
    },
    /// Stop a listed workload: SIGTERM its process groups, SIGKILL after 5s.
    StopWorkload {
        id: String,
    },
    /// Mark this running process as expected until it exits.
    Recognize {
        process: Box<ProcessInfo>,
    },
    Unrecognize {
        process: Box<ProcessInfo>,
    },
    /// Remove a stopped managed process from the registry.
    Clear {
        name: String,
    },
    Restart {
        name: String,
    },
    Logs {
        name: String,
        tail: Option<usize>,
    },
    Answer {
        decision: String,
        answer: DecisionAnswer,
    },
    /// What agents left on disk, from the last scan. `refresh` starts a new
    /// scan without waiting for it.
    Disk {
        #[serde(default)]
        refresh: bool,
    },
    /// Check each leftover again and remove the ones that are still safe to.
    DeleteLeftovers {
        ids: Vec<String>,
    },
    /// Quit the engine. Managed processes keep running.
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Response {
    Hello {
        version: u32,
    },
    Ensured {
        process: ProcessInfo,
        already_running: bool,
    },
    Process {
        process: ProcessInfo,
    },
    Snapshot {
        processes: Vec<ProcessInfo>,
        decisions: Vec<Decision>,
        #[serde(default)]
        system: SystemMetrics,
        #[serde(default)]
        notifications: NotificationStatus,
        #[serde(default)]
        updates: UpdateStatus,
        /// Heaviest apps on the whole computer, by CPU and by memory.
        #[serde(default)]
        apps: Vec<AppUsage>,
        #[serde(default)]
        job_runs: Vec<JobRun>,
        #[serde(default)]
        settings: Settings,
        /// Heaviest workloads, by CPU and by memory.
        #[serde(default)]
        workloads: Vec<Workload>,
        #[serde(default)]
        strain: Option<Strain>,
        /// Workloads the user stopped in the last day, newest first.
        #[serde(default)]
        stopped_workloads: Vec<StoppedWorkload>,
        #[serde(default)]
        disk: DiskSummary,
    },
    Disk {
        report: DiskReport,
    },
    LeftoversDeleted {
        results: Vec<Deletion>,
    },
    Logs {
        text: String,
    },
    Ok,
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_fixture_uses_the_real_snapshot_contract() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../scripts/fixtures/process-list.json"))
                .unwrap();
        assert_eq!(
            fixture["protocol_version"].as_u64(),
            Some(u64::from(PROTOCOL_VERSION))
        );
        let response: Response = serde_json::from_value(fixture["snapshot"].clone()).unwrap();
        let Response::Snapshot {
            processes,
            decisions,
            ..
        } = response
        else {
            panic!("fixture must contain a snapshot");
        };
        assert!(processes.iter().any(|p| p.origin == Origin::Managed));
        assert!(
            processes
                .iter()
                .any(|p| p.origin == Origin::Unmanaged && !p.recognized)
        );
        assert!(processes.iter().any(|p| p.recognized && p.app.is_some()));
        assert!(processes.iter().any(|p| p.recognized && p.app.is_none()));
        assert!(
            decisions
                .iter()
                .all(|d| processes.iter().any(|p| p.id == d.process))
        );
        let disk: DiskReport = serde_json::from_value(fixture["disk"].clone()).unwrap();
        assert!(disk.leftovers.iter().any(|l| l.deletable));
        assert!(disk.leftovers.iter().any(|l| !l.deletable));
    }

    #[test]
    fn new_starts_require_a_known_harness() {
        let spawn = serde_json::json!({
            "name": "web", "command": ["pnpm", "dev"], "cwd": "/tmp", "owner": null
        });
        assert!(serde_json::from_value::<Spawn>(spawn.clone()).is_err());
        let mut spawn = spawn;
        spawn["agent"] = serde_json::json!({"harness": "made-up"});
        assert!(serde_json::from_value::<Spawn>(spawn.clone()).is_err());
        spawn["agent"] = serde_json::json!({"harness": "claude-code", "thread_id": "abc"});
        let parsed: Spawn = serde_json::from_value(spawn).unwrap();
        assert_eq!(parsed.agent.harness, Harness::ClaudeCode);
        assert_eq!(parsed.agent.thread_id.as_deref(), Some("abc"));
        for value in Harness::VALUES {
            let harness: Harness = value.parse().unwrap();
            assert_eq!(serde_json::to_value(harness).unwrap(), *value);
        }
    }

    #[test]
    fn legacy_records_load_and_group_keys_keep_workspaces_and_sessions_separate() {
        let legacy = serde_json::json!({
            "id": "old", "name": "web", "kind": "pnpm", "origin": "managed",
            "status": {"state": "running"}, "command": ["pnpm", "dev"],
            "cwd": "/repos/a/web", "repo": "/repos/a/web", "branch": "main",
            "owner": null, "pid": 1, "ports": [], "started_at_ms": 1,
            "last_output_ms": null, "log_path": null, "metrics": null
        });
        let mut process: ProcessInfo = serde_json::from_value(legacy).unwrap();
        assert!(process.agent.is_none());
        assert!(!process.job && process.peak.is_none() && process.project.is_none());
        assert!(process.ended_at_ms.is_none());
        assert!(process.group().label().starts_with("Unattributed"));
        process.agent = Some(AgentMetadata {
            harness: Harness::Codex,
            thread_id: Some("one".into()),
            agent_id: None,
        });
        let original = process.group();
        let restored: ProcessInfo =
            serde_json::from_str(&serde_json::to_string(&process).unwrap()).unwrap();
        assert_eq!(original, restored.group());
        process.repo = Some("/repos/b/web".into());
        assert_ne!(original, process.group());
        process.repo = Some("/repos/a/web".into());
        process.agent.as_mut().unwrap().thread_id = Some("two".into());
        assert_ne!(original, process.group());
        process.agent.as_mut().unwrap().thread_id = Some("one".into());
        process.branch = Some("feature".into());
        assert_ne!(original, process.group());
    }

    #[test]
    fn snapshots_from_older_engines_have_unavailable_system_metrics() {
        let response: Response =
            serde_json::from_str(r#"{"type":"snapshot","processes":[],"decisions":[]}"#).unwrap();
        let Response::Snapshot {
            system,
            notifications,
            settings,
            ..
        } = response
        else {
            panic!("expected snapshot");
        };
        assert_eq!(notifications, NotificationStatus::Unavailable);
        assert!(
            !settings.agents_wait_for_jobs,
            "agents never wait unless allowed"
        );
        assert!(system.cpu_percent.is_none());
        assert_eq!(system.memory_total_bytes, 0);
        assert_eq!(system.sampled_at_ms, 0);
    }

    #[test]
    fn snapshots_preserve_cached_system_readings() {
        let response = Response::Snapshot {
            processes: vec![],
            decisions: vec![],
            notifications: NotificationStatus::Enabled,
            updates: UpdateStatus::default(),
            apps: vec![],
            job_runs: vec![],
            settings: Settings::default(),
            workloads: vec![],
            strain: Some(Strain {
                since_ms: 100,
                cause: StrainCause::Cpu,
                critical: false,
            }),
            stopped_workloads: vec![],
            disk: DiskSummary::default(),
            system: SystemMetrics {
                cpu_percent: Some(42.0),
                memory_used_bytes: 12_000,
                memory_total_bytes: 16_000,
                memory_available_bytes: 4_000,
                swap_used_bytes: 500,
                sampled_at_ms: 123_456,
                memory_pressure: Some(MemoryPressure::Warning),
            },
        };
        let json = serde_json::to_string(&response).unwrap();
        let Response::Snapshot { system, strain, .. } = serde_json::from_str(&json).unwrap() else {
            panic!("expected snapshot");
        };
        assert_eq!(strain.map(|s| s.cause), Some(StrainCause::Cpu));
        assert_eq!(system.cpu_percent, Some(42.0));
        assert_eq!(system.memory_used_bytes, 12_000);
        assert_eq!(system.memory_total_bytes, 16_000);
        assert_eq!(system.memory_available_bytes, 4_000);
        assert_eq!(system.swap_used_bytes, 500);
        assert_eq!(system.sampled_at_ms, 123_456);
        assert_eq!(system.memory_pressure, Some(MemoryPressure::Warning));
    }

    #[test]
    fn messages_round_trip_as_tagged_json() {
        let request = Request::Ensure(Spawn {
            agent: AgentMetadata {
                harness: Harness::Codex,
                thread_id: Some("thread-1".into()),
                agent_id: None,
            },
            name: "web".into(),
            command: vec!["pnpm".into(), "dev".into()],
            cwd: "/tmp".into(),
            owner: None,
            job: false,
            env: BTreeMap::new(),
        });
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.starts_with(r#"{"type":"ensure""#));
        serde_json::from_str::<Request>(&json).unwrap();

        let response = Response::Logs {
            text: "ready".into(),
        };
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(json, r#"{"type":"logs","text":"ready"}"#);
        serde_json::from_str::<Response>(&json).unwrap();
    }

    #[test]
    fn metrics_saved_as_resident_size_still_load() {
        let old: Metrics = serde_json::from_str(r#"{"cpu_percent": 1.0, "rss_bytes": 5}"#).unwrap();
        assert_eq!(old.memory_bytes, 5);
    }

    #[test]
    fn kind_from_exe() {
        assert_eq!(
            ProcessKind::from_exe("/opt/homebrew/bin/pnpm"),
            ProcessKind::Pnpm
        );
        assert_eq!(ProcessKind::from_exe("python3.12"), ProcessKind::Python);
        assert_eq!(
            ProcessKind::from_exe("/Library/Frameworks/Python.framework/Versions/3.13/Python"),
            ProcessKind::Python
        );
        assert_eq!(
            ProcessKind::from_exe("vite"),
            ProcessKind::Other("vite".into())
        );
    }
}
