//! The registry: managed processes, their metrics, and the decisions the
//! staleness rule raises about them.
//!
//! Managed processes are started in their own session (`setsid`) with stdout
//! and stderr pointing straight at a log file. That is what lets them outlive
//! the engine: after a restart the engine re-adopts them from `state.json`,
//! checking pid *and* start time so a recycled pid is never mistaken for one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use pinch_client::{home, logs_dir, now_ms, project_root};
use pinch_proto::{
    AppUsage, Close, Decision, DecisionAnswer, JobRun, Metrics, Origin, ProcessId, ProcessInfo,
    ProcessKind, Settings, Spawn, Status, StoppedWorkload, Strain, SystemMetrics, Workload,
};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::disk::{Disk, Roots};
use crate::workloads::{self, StrainTracker};
use crate::{discovery, usage};

pub struct Config {
    /// How long a server may be silent and unconnected before we ask about it.
    pub stale_after: Duration,
}

impl Config {
    pub fn from_env() -> Self {
        let secs = std::env::var("PINCH_STALE_AFTER_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2 * 60 * 60);
        Self {
            stale_after: Duration::from_secs(secs),
        }
    }
}

/// Callbacks to consumers of engine decisions. They are invoked while the registry lock
/// is held, so they must only enqueue work.
type DecisionsChanged = Box<dyn Fn(&[Decision]) + Send + Sync>;
type StrainChanged = Box<dyn Fn(Option<Strain>) + Send + Sync>;

pub struct Hooks {
    pub decisions_changed: DecisionsChanged,
    pub strain_changed: StrainChanged,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            decisions_changed: Box::new(|_| {}),
            strain_changed: Box::new(|_| {}),
        }
    }
}

/// Everything a client's snapshot shows, read under one lock.
pub struct Snapshot {
    pub processes: Vec<ProcessInfo>,
    pub decisions: Vec<Decision>,
    pub system: SystemMetrics,
    pub apps: Vec<AppUsage>,
    pub job_runs: Vec<JobRun>,
    pub settings: Settings,
    pub workloads: Vec<Workload>,
    pub strain: Option<Strain>,
    pub stopped_workloads: Vec<StoppedWorkload>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    info: ProcessInfo,
    /// sysinfo's start time (seconds) of the root pid: the pid-reuse guard.
    start_time_s: u64,
    kept: bool,
    #[serde(default)]
    last_activity_ms: u64,
    #[serde(default)]
    pending_decision: Option<Decision>,
    /// Not persisted: environments hold secrets.
    #[serde(skip)]
    env: BTreeMap<String, String>,
}

struct Inner {
    entries: Vec<Entry>,
    decisions: Vec<Decision>,
    unmanaged: Vec<ProcessInfo>,
    recognized_processes: Vec<ProcessId>,
    recognized_path: PathBuf,
    system_metrics: SystemMetrics,
    apps: Vec<AppUsage>,
    job_runs: Vec<JobRun>,
    settings: Settings,
    /// The heaviest workloads from the last sample, and their process groups.
    workloads: Vec<(Workload, Vec<workloads::Group>)>,
    strain: Option<Strain>,
    stopped_workloads: Vec<StoppedWorkload>,
    counter: u64,
    last_decisions: Vec<String>,
    last_activity_saved_ms: u64,
}

/// What only the sampler touches. Refreshing every process on the machine is
/// slow under load, so it happens here, outside the registry lock.
struct Sampler {
    sys: System,
    cpu_totals: HashMap<u32, u64>,
    system_sampled_at: Option<Instant>,
    /// Process trees of servers the list already shows, from the last tick.
    server_pids: HashSet<u32>,
    strain: StrainTracker,
    /// Each workload by its root process group, from when it was first seen.
    workloads: HashMap<u32, Known>,
}

/// What a workload keeps from when Pinch first saw it.
struct Known {
    id: String,
    /// Learned while its parents were alive.
    started_by: Option<String>,
}

pub struct Engine {
    inner: Mutex<Inner>,
    sampler: Mutex<Sampler>,
    cfg: Config,
    hooks: Hooks,
    disk: Arc<Disk>,
}

fn refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .with_cwd(UpdateKind::OnlyIfNotSet)
}

/// A fresh reading of one process, independent of the sampler.
fn process_system(pid: u32) -> System {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
        true,
        refresh_kind(),
    );
    sys
}

fn refresh_system_metrics(sampler: &mut Sampler) -> SystemMetrics {
    sampler.sys.refresh_cpu_usage();
    sampler.sys.refresh_memory();
    let cpu_percent = sampler
        .system_sampled_at
        .filter(|at| at.elapsed() >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL)
        .map(|_| sampler.sys.global_cpu_usage().clamp(0.0, 100.0));
    sampler.system_sampled_at = Some(Instant::now());
    SystemMetrics {
        cpu_percent,
        memory_used_bytes: sampler.sys.used_memory(),
        memory_total_bytes: sampler.sys.total_memory(),
        memory_available_bytes: sampler.sys.available_memory(),
        swap_used_bytes: sampler.sys.used_swap(),
        sampled_at_ms: now_ms(),
        memory_pressure: usage::memory_pressure(),
    }
}

impl Engine {
    pub fn new(cfg: Config, hooks: Hooks) -> Result<Arc<Self>> {
        fs::create_dir_all(logs_dir())?;
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());

        let mut entries: Vec<Entry> = fs::read(state_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let now = now_ms();
        for entry in &mut entries {
            if entry.info.status.is_alive() && !is_same_process(&sys, entry) {
                entry.info.status = Status::Exited { code: None };
            }
            if entry.pending_decision.is_none() {
                entry.last_activity_ms = now;
            }
        }
        let decisions: Vec<Decision> = entries
            .iter_mut()
            .filter_map(|entry| {
                let decision = entry.pending_decision.take()?;
                (entry.info.origin == Origin::Managed
                    && entry.info.status.is_alive()
                    && !entry.kept
                    && decision.process == entry.info.id)
                    .then_some(decision)
            })
            .collect();

        let recognized_path = home().join("recognized.json");
        let recognized_processes = load_recognized(&recognized_path);
        let mut sampler = Sampler {
            sys,
            cpu_totals: HashMap::new(),
            system_sampled_at: None,
            server_pids: HashSet::new(),
            strain: StrainTracker::default(),
            workloads: HashMap::new(),
        };
        let inner = Inner {
            entries,
            last_decisions: decisions.iter().map(|d| d.id.clone()).collect(),
            decisions,
            unmanaged: Vec::new(),
            recognized_processes,
            recognized_path,
            system_metrics: refresh_system_metrics(&mut sampler),
            apps: Vec::new(),
            job_runs: fs::read(job_runs_path())
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            settings: fs::read(settings_path())
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            workloads: Vec::new(),
            strain: None,
            stopped_workloads: fs::read(stopped_workloads_path())
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            counter: 0,
            last_activity_saved_ms: now,
        };
        let engine = Arc::new(Self {
            inner: Mutex::new(inner),
            sampler: Mutex::new(sampler),
            cfg,
            hooks,
            disk: Disk::new(Roots::from_env()),
        });
        save(&engine.lock());
        Ok(engine)
    }

    pub(crate) fn disk(&self) -> &Arc<Disk> {
        &self.disk
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- requests ---------------------------------------------------------

    /// Start unless an equivalent process is already running in this repo.
    /// Everything happens under one lock, so concurrent callers get one process.
    pub fn ensure(self: &Arc<Self>, spawn: Spawn) -> Result<(ProcessInfo, bool)> {
        let mut inner = self.lock();
        let key = repo_key(&spawn.cwd);
        let existing = inner.entries.iter().position(|e| {
            e.info.status.is_alive()
                && repo_key_of(&e.info) == key
                && (e.info.name == spawn.name || e.info.command == spawn.command)
        });
        if let Some(idx) = existing {
            let entry = &mut inner.entries[idx];
            if entry.info.command != spawn.command {
                bail!(
                    "'{}' is already running in this repo with a different command ({}); \
                     use `{} restart {}` or pick another name",
                    entry.info.name,
                    entry.info.command.join(" "),
                    pinch_client::installation::cli_name(),
                    entry.info.name
                );
            }
            entry.last_activity_ms = now_ms();
            entry.info.status = Status::Running;
            let info = entry.info.clone();
            drop_decisions_for(&mut inner, &info.id);
            sync_attention(&self.hooks, &mut inner);
            save(&inner);
            return Ok((info, true));
        }
        let info = self.spawn_locked(&mut inner, spawn)?;
        Ok((info, false))
    }

    pub fn run(self: &Arc<Self>, spawn: Spawn) -> Result<ProcessInfo> {
        let mut inner = self.lock();
        if inner
            .entries
            .iter()
            .any(|e| e.info.status.is_alive() && e.info.name == spawn.name)
        {
            bail!(
                "'{}' is already running; use `ensure` or `restart`",
                spawn.name
            );
        }
        self.spawn_locked(&mut inner, spawn)
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        let mut processes: Vec<ProcessInfo> =
            inner.entries.iter().map(|e| e.info.clone()).collect();
        processes.extend(inner.unmanaged.iter().cloned().map(|mut p| {
            p.recognized = p.app.is_some() || inner.recognized_processes.contains(&p.id);
            p
        }));
        let day_ago = now_ms().saturating_sub(24 * 60 * 60 * 1000);
        Snapshot {
            processes,
            decisions: inner.decisions.clone(),
            system: inner.system_metrics,
            apps: inner.apps.clone(),
            job_runs: inner.job_runs.clone(),
            settings: inner.settings,
            workloads: inner.workloads.iter().map(|(w, _)| w.clone()).collect(),
            strain: inner.strain,
            stopped_workloads: inner
                .stopped_workloads
                .iter()
                .filter(|s| s.stopped_at_ms >= day_ago)
                .cloned()
                .collect(),
        }
    }

    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        let mut inner = self.lock();
        let path = settings_path();
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&settings)?)
            .and_then(|()| fs::rename(&tmp, &path))
            .with_context(|| format!("could not save settings to {}", path.display()))?;
        inner.settings = settings;
        Ok(())
    }

    pub fn recognize(&self, reviewed: &ProcessInfo) -> Result<()> {
        let mut inner = self.lock();
        let info = inner
            .unmanaged
            .iter()
            .find(|p| p.id == reviewed.id)
            .ok_or_else(|| anyhow!("discovered process is no longer available; review it again"))?;
        let mut processes = inner.recognized_processes.clone();
        if !processes.contains(&info.id) {
            processes.push(info.id.clone());
        }
        save_recognized(&inner.recognized_path, &processes)?;
        inner.recognized_processes = processes;
        Ok(())
    }

    pub fn unrecognize(&self, reviewed: &ProcessInfo) -> Result<()> {
        let mut inner = self.lock();
        let info = inner
            .unmanaged
            .iter()
            .find(|p| p.id == reviewed.id)
            .ok_or_else(|| anyhow!("discovered process is no longer available; review it again"))?;
        let processes: Vec<_> = inner
            .recognized_processes
            .iter()
            .filter(|id| **id != info.id)
            .cloned()
            .collect();
        save_recognized(&inner.recognized_path, &processes)?;
        inner.recognized_processes = processes;
        Ok(())
    }

    pub fn stop(&self, target: &str) -> Result<ProcessInfo> {
        let mut inner = self.lock();
        if let Some(idx) = find_managed(&inner, target) {
            let entry = &mut inner.entries[idx];
            if let (true, Some(pid)) = (entry.info.status.is_alive(), entry.info.pid) {
                terminate_group(pid);
                entry.info.status = Status::Exited { code: None };
                entry.info.ports.clear();
                entry.info.metrics = None;
            }
            let info = entry.info.clone();
            drop_decisions_for(&mut inner, &info.id);
            sync_attention(&self.hooks, &mut inner);
            save(&inner);
            return Ok(info);
        }
        if let Some(info) = find_unmanaged(&inner, target) {
            bail!(
                "'{}' was discovered, not registered through Pinch; discovered processes are read-only",
                info.name
            );
        }
        bail!("no process matching '{target}'")
    }

    pub fn stop_discovered(&self, confirmed: &ProcessInfo) -> Result<ProcessInfo> {
        let inner = self.lock();
        let info = inner
            .unmanaged
            .iter()
            .find(|p| p.id == confirmed.id)
            .ok_or_else(|| anyhow!("discovered process is no longer available; review it again"))?
            .clone();
        let pid = info.pid.ok_or_else(|| anyhow!("process has no PID"))?;
        if pid <= 1 || pid == std::process::id() || confirmed.origin != Origin::Unmanaged {
            bail!("refusing to terminate a protected process");
        }
        let fresh = process_system(pid);
        let process = fresh
            .process(Pid::from_u32(pid))
            .ok_or_else(|| anyhow!("process has already exited"))?;
        let command: Vec<String> = process
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let executable = process.exe().map(|p| p.to_string_lossy().into_owned());
        let cwd = process
            .cwd()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if info.id.0 != format!("pid:{pid}:{}", process.start_time())
            || confirmed.pid != Some(pid)
            || confirmed.command != command
            || confirmed.executable != executable
            || confirmed.cwd != cwd
            || confirmed.started_at_ms != process.start_time() * 1000
        {
            bail!("process identity changed; review it again before stopping");
        }
        // Discovered listeners can share a session with unrelated applications.
        if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(info)
    }

    /// SIGTERM a usage-list process that the latest scan offered to close.
    pub fn terminate_app(&self, pid: u32, started_at_s: u64) -> Result<()> {
        let close = Close::Terminate { pid, started_at_s };
        if !self.lock().apps.iter().any(|app| app.close == Some(close)) {
            bail!("that process is no longer listed; refresh and try again");
        }
        let fresh = process_system(pid);
        let process = fresh
            .process(Pid::from_u32(pid))
            .ok_or_else(|| anyhow!("it has already exited"))?;
        if process.start_time() != started_at_s {
            bail!("process identity changed; refresh and try again");
        }
        // SAFETY: plain signal delivery to one verified PID.
        if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    /// Stop a listed workload, whoever started it: SIGTERM each of its process
    /// groups, then SIGKILL what is left after five seconds. Each group must
    /// still be the one that was measured.
    pub fn stop_workload(&self, id: &str) -> Result<Workload> {
        let mut inner = self.lock();
        let (workload, groups) = inner
            .workloads
            .iter()
            .find(|(w, _)| w.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("that workload is no longer listed; refresh and try again"))?;
        // SAFETY: getpgrp has no preconditions.
        let own_group = unsafe { libc::getpgrp() } as u32;
        if groups.iter().any(|g| g.pgid <= 1 || g.pgid == own_group) {
            bail!("refusing to stop Pinch or the system");
        }
        // A process group id is reused only once the group is empty, so a
        // group is the same one while any process measured in it remains.
        let current: Vec<u32> = groups
            .iter()
            .filter(|g| {
                usage::group_members(g.pgid)
                    .iter()
                    .any(|member| g.members.contains(member))
            })
            .map(|g| g.pgid)
            .collect();
        if current.first() != groups.first().map(|g| &g.pgid) {
            bail!(
                "{} has already exited or changed; refresh and try again",
                workload.name
            );
        }
        if let Some(process) = &workload.process
            && let Some(entry) = inner.entries.iter_mut().find(|e| &e.info.id == process)
        {
            entry.info.status = Status::Exited { code: None };
            entry.info.ports.clear();
            entry.info.metrics = None;
            drop_decisions_for(&mut inner, process);
            sync_attention(&self.hooks, &mut inner);
            save(&inner);
        }
        terminate_groups(current);
        let stopped = StoppedWorkload {
            workload: workload.clone(),
            stopped_at_ms: now_ms(),
            strain: inner.strain.map(|s| s.cause),
        };
        inner.stopped_workloads.insert(0, stopped);
        inner.stopped_workloads.truncate(MAX_STOPPED_WORKLOADS);
        save_stopped_workloads(&inner.stopped_workloads);
        inner.workloads.retain(|(w, _)| w.id != id);
        Ok(workload)
    }

    pub fn clear(&self, target: &str) -> Result<()> {
        let mut inner = self.lock();
        let idx = find_managed(&inner, target)
            .ok_or_else(|| anyhow!("no managed process matching '{target}'"))?;
        if inner.entries[idx].info.status.is_alive() {
            bail!("stop '{}' before clearing it", inner.entries[idx].info.name);
        }
        let entry = inner.entries.remove(idx);
        drop_decisions_for(&mut inner, &entry.info.id);
        sync_attention(&self.hooks, &mut inner);
        save(&inner);
        Ok(())
    }

    pub fn restart(self: &Arc<Self>, target: &str) -> Result<ProcessInfo> {
        let (spawn, pid) = {
            let inner = self.lock();
            let idx = find_managed(&inner, target)
                .ok_or_else(|| anyhow!("no managed process matching '{target}'"))?;
            let entry = &inner.entries[idx];
            let agent = entry.info.agent.clone().context(
                "this legacy process has no harness; stop it and use run/ensure with --harness",
            )?;
            let spawn = Spawn {
                agent,
                name: entry.info.name.clone(),
                command: entry.info.command.clone(),
                cwd: entry.info.cwd.clone(),
                owner: entry.info.owner.clone(),
                job: entry.info.job,
                env: entry.env.clone(),
            };
            (
                spawn,
                entry
                    .info
                    .status
                    .is_alive()
                    .then_some(entry.info.pid)
                    .flatten(),
            )
        };
        if let Some(pid) = pid {
            terminate_group(pid);
            // Wait (without holding the lock) so the new process can have the port.
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            while pid_alive(pid) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let mut inner = self.lock();
        if let Some(idx) = find_managed(&inner, &spawn.name) {
            inner.entries[idx].info.status = Status::Exited { code: None };
        }
        self.spawn_locked(&mut inner, spawn)
    }

    pub fn logs(&self, target: &str, tail: usize) -> Result<String> {
        let path = {
            let inner = self.lock();
            let idx = find_managed(&inner, target).ok_or_else(|| {
                anyhow!("no managed process matching '{target}' (unmanaged processes have no logs)")
            })?;
            inner.entries[idx]
                .info
                .log_path
                .clone()
                .context("no log file")?
        };
        Ok(tail_lines(Path::new(&path), tail)?)
    }

    pub fn answer(&self, decision_id: &str, answer: DecisionAnswer) -> Result<()> {
        let mut inner = self.lock();
        let decision = inner
            .decisions
            .iter()
            .find(|d| d.id == decision_id)
            .cloned()
            .ok_or_else(|| anyhow!("decision {decision_id} is no longer pending"))?;
        let idx = inner
            .entries
            .iter()
            .position(|e| e.info.id == decision.process);
        match (answer, idx) {
            (DecisionAnswer::Kill, Some(idx)) => {
                let pid = inner.entries[idx].info.pid.context("process has no PID")?;
                let sys = process_system(pid);
                if inner.entries[idx].info.origin != Origin::Managed
                    || !is_same_process(&sys, &inner.entries[idx])
                {
                    drop_decisions_for(&mut inner, &decision.process);
                    sync_attention(&self.hooks, &mut inner);
                    save(&inner);
                    bail!("process identity changed; the stale suggestion was dismissed");
                }
                terminate_group(pid);
                inner.entries[idx].info.status = Status::Exited { code: None };
                inner.entries[idx].info.metrics = None;
                inner.entries[idx].info.ports.clear();
            }
            (DecisionAnswer::Keep, Some(idx)) => {
                inner.entries[idx].kept = true;
                inner.entries[idx].info.status = Status::Running;
            }
            (_, None) => {}
        }
        inner.decisions.retain(|d| d.id != decision_id);
        sync_attention(&self.hooks, &mut inner);
        save(&inner);
        Ok(())
    }

    // ---- spawning ---------------------------------------------------------

    fn spawn_locked(self: &Arc<Self>, inner: &mut Inner, spawn: Spawn) -> Result<ProcessInfo> {
        let program = spawn.command.first().context("empty command")?.clone();
        let key = repo_key(&spawn.cwd);
        inner.entries.retain(|e| {
            let replaced = !e.info.status.is_alive()
                && e.info.name == spawn.name
                && repo_key_of(&e.info) == key;
            if replaced && let Some(log) = &e.info.log_path {
                let _ = fs::remove_file(log);
            }
            !replaced
        });
        inner.counter += 1;
        let id = format!("{:x}{:x}", now_ms() & 0xffff_ffff, inner.counter);
        let log_path = logs_dir().join(format!("{}-{id}.log", sanitize(&spawn.name)));
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;

        let mut cmd = Command::new(&program);
        cmd.args(&spawn.command[1..])
            .current_dir(&spawn.cwd)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        if !spawn.env.is_empty() {
            cmd.env_clear().envs(&spawn.env);
        }
        cmd.env("PINCH_PROCESS", &spawn.name);
        // SAFETY: setsid is async-signal-safe, which is all pre_exec may call.
        // The child becomes a session and group leader, so `killpg(pid)`
        // reaches everything it spawns and it survives the engine.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to start `{}`", spawn.command.join(" ")))?;
        let pid = child.id();

        let sys = process_system(pid);
        let start_time_s = sys
            .process(Pid::from_u32(pid))
            .map_or(0, |p| p.start_time());

        let (repo, branch) = find_repo(Path::new(&spawn.cwd));
        let info = ProcessInfo {
            agent: Some(spawn.agent.clone()),
            id: ProcessId(id.clone()),
            name: spawn.name.clone(),
            kind: ProcessKind::from_exe(&program),
            origin: Origin::Managed,
            recognized: false,
            status: Status::Running,
            command: spawn.command.clone(),
            cwd: spawn.cwd.clone(),
            executable: sys
                .process(Pid::from_u32(pid))
                .and_then(|p| p.exe())
                .map(|p| p.to_string_lossy().into_owned()),
            app_bundle: None,
            launcher_app: None,
            app: None,
            repo: repo.map(|r| r.to_string_lossy().into_owned()),
            project: project_root(Path::new(&spawn.cwd)).map(|r| r.to_string_lossy().into_owned()),
            branch,
            owner: spawn.owner.clone(),
            pid: Some(pid),
            ports: Vec::new(),
            started_at_ms: now_ms(),
            last_output_ms: None,
            log_path: Some(log_path.to_string_lossy().into_owned()),
            metrics: None,
            job: spawn.job,
            peak: None,
            ended_at_ms: None,
        };
        inner.entries.push(Entry {
            info: info.clone(),
            start_time_s,
            kept: false,
            last_activity_ms: now_ms(),
            pending_decision: None,
            env: spawn.env,
        });
        save(inner);

        // Reap the child so it never lingers as a zombie, and learn its exit code.
        let engine = Arc::clone(self);
        let process_id = ProcessId(id);
        std::thread::spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code());
            engine.mark_exited(&process_id, code);
        });
        Ok(info)
    }

    fn mark_exited(&self, id: &ProcessId, code: Option<i32>) {
        let mut inner = self.lock();
        let now = now_ms();
        let mut finished_job = None;
        if let Some(entry) = inner.entries.iter_mut().find(|e| &e.info.id == id)
            && entry.info.status.is_alive()
        {
            entry.info.status = Status::Exited { code };
            entry.info.metrics = None;
            entry.info.ports.clear();
            entry.info.ended_at_ms = Some(now);
            finished_job = completed_run(&entry.info, code, now);
        }
        if let Some(run) = finished_job {
            record_job_run(&mut inner.job_runs, run);
            save_job_runs(&inner.job_runs);
        }
        drop_decisions_for(&mut inner, id);
        sync_attention(&self.hooks, &mut inner);
        save(&inner);
    }

    // ---- sampling ---------------------------------------------------------

    /// One sampling pass: refresh metrics and ports, discover unmanaged
    /// listeners, and evaluate the staleness rule.
    pub fn tick(&self) {
        // Socket discovery and the process scan are slow, especially when the
        // machine is busy; do both before taking the registry lock so requests
        // such as the popover's snapshot never wait on them. The sampler lock
        // only serializes concurrent ticks.
        let listeners = discovery::listeners();
        let connected_ports = discovery::established_local_ports();

        let mut guard = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        let sampler = &mut *guard;
        let system_metrics = refresh_system_metrics(sampler);
        sampler
            .sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
        let cpu_totals: HashMap<u32, u64> = sampler
            .sys
            .processes()
            .iter()
            .map(|(pid, process)| (pid.as_u32(), process.accumulated_cpu_time()))
            .collect();
        let cpu_advanced: HashSet<u32> = cpu_totals
            .iter()
            .filter(|(pid, total)| {
                sampler
                    .cpu_totals
                    .get(pid)
                    .is_some_and(|previous| *total > previous)
            })
            .map(|(pid, _)| *pid)
            .collect();
        sampler.cpu_totals = cpu_totals;
        let now = now_ms();
        let strain = sampler.strain.update(&system_metrics, now);
        let sys = &sampler.sys;
        self.disk.set_busy(
            sys.processes()
                .values()
                .filter_map(|p| p.cwd().map(Path::to_path_buf))
                .collect(),
        );
        let children = children_map(sys);
        let memory: HashMap<u32, u64> = sys
            .processes()
            .iter()
            .map(|(pid, process)| {
                let pid = pid.as_u32();
                (
                    pid,
                    usage::footprint(pid).unwrap_or_else(|| process.memory()),
                )
            })
            .collect();
        let found = find_workloads(sys, &cpu_advanced, &memory);
        let mut skip: HashSet<u32> = found.iter().flat_map(|w| w.pids.clone()).collect();
        skip.extend(&sampler.server_pids);
        let apps = usage::top_apps(sys, &cpu_advanced, &memory, &skip);
        // Remember each workload from when Pinch first saw it, so it keeps
        // its id and starter after the shell that started it exits.
        let known = &mut sampler.workloads;
        let roots: HashSet<u32> = found.iter().map(|w| w.groups[0].pgid).collect();
        known.retain(|pgid, _| roots.contains(pgid));
        for workload in &found {
            let root = &workload.groups[0];
            known.entry(root.pgid).or_insert_with(|| Known {
                id: format!("w:{}:{}", root.pgid, root.members[0].1),
                started_by: workload_starter(sys, workload.origin),
            });
        }
        let mut workloads: Vec<(Workload, Vec<workloads::Group>)> = heaviest(&found)
            .into_iter()
            .map(|w| {
                let known = &known[&w.groups[0].pgid];
                (
                    describe_workload(sys, w, known.id.clone(), known.started_by.clone()),
                    w.groups.clone(),
                )
            })
            .collect();

        let mut inner = self.lock();
        inner.system_metrics = system_metrics;
        inner.apps = apps;
        // Workloads started through Pinch take its name and attribution.
        for (workload, groups) in &mut workloads {
            if let Some(entry) = inner.entries.iter().find(|e| {
                e.info.status.is_alive() && e.info.pid.is_some_and(|pid| pid == groups[0].pgid)
            }) {
                workload.process = Some(entry.info.id.clone());
                workload.name = entry.info.name.clone();
                if let Some(agent) = &entry.info.agent {
                    workload.started_by = Some(agent.harness.label().to_string());
                }
            }
        }
        inner.workloads = workloads;
        if inner.strain != strain {
            inner.strain = strain;
            (self.hooks.strain_changed)(strain);
        }
        let mut managed_pids: HashSet<u32> = HashSet::new();
        let mut changed = false;
        let mut activity_changed = false;

        for i in 0..inner.entries.len() {
            if !inner.entries[i].info.status.is_alive() {
                continue;
            }
            if !is_same_process(sys, &inner.entries[i]) {
                // Adopted after an engine restart, so there is no waiter thread.
                let id = inner.entries[i].info.id.clone();
                inner.entries[i].info.status = Status::Exited { code: None };
                inner.entries[i].info.metrics = None;
                inner.entries[i].info.ports.clear();
                drop_decisions_for(&mut inner, &id);
                changed = true;
                continue;
            }
            let Some(root) = inner.entries[i].info.pid else {
                continue;
            };
            let tree = descendants(&children, root);
            managed_pids.extend(&tree);

            let (cpu, rss) = tree_usage(sys, &tree, &cpu_advanced);
            let mut ports: Vec<u16> = listeners
                .iter()
                .filter(|(pid, _)| tree.contains(pid))
                .map(|(_, port)| *port)
                .collect();
            ports.sort_unstable();
            ports.dedup();

            let entry = &mut inner.entries[i];
            entry.info.metrics = Some(Metrics {
                cpu_percent: cpu,
                memory_bytes: rss,
            });
            let peak = entry.info.peak.get_or_insert(Metrics {
                cpu_percent: 0.0,
                memory_bytes: 0,
            });
            peak.cpu_percent = peak.cpu_percent.max(cpu);
            peak.memory_bytes = peak.memory_bytes.max(rss);
            entry.info.ports = ports;
            entry.info.last_output_ms = entry
                .info
                .log_path
                .as_deref()
                .and_then(|p| fs::metadata(p).ok())
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
        }

        // Recent use holds off suggestions even after a connection closes.
        for entry in &mut inner.entries {
            if entry.info.status.is_alive()
                && (entry.info.ports.iter().any(|p| connected_ports.contains(p))
                    || entry.info.metrics.is_some_and(|m| m.cpu_percent >= 5.0))
            {
                entry.last_activity_ms = now;
                activity_changed = true;
            }
        }

        // Require a full quiet interval across output, connections, CPU and ensure.
        let stale_after_ms = self.cfg.stale_after.as_millis() as u64;
        for i in 0..inner.entries.len() {
            let entry = &inner.entries[i];
            if !entry.info.status.is_alive() || entry.info.origin != Origin::Managed {
                continue;
            }
            let last_activity = entry
                .info
                .last_output_ms
                .unwrap_or(0)
                .max(entry.info.started_at_ms)
                .max(entry.last_activity_ms);
            let silent_ms = now.saturating_sub(last_activity);
            let connected = entry.info.ports.iter().any(|p| connected_ports.contains(p));
            let stale = silent_ms >= stale_after_ms && !connected && !entry.kept;

            let id = entry.info.id.clone();
            let has_decision = inner.decisions.iter().any(|d| d.process == id);
            if stale && !has_decision {
                let name = entry.info.name.clone();
                let seq = inner.counter + 1;
                let port = entry
                    .info
                    .ports
                    .first()
                    .map(|p| format!(" (:{p})"))
                    .unwrap_or_default();
                let decision = Decision {
                    id: format!("d{:x}{:x}", now & 0xffff_ffff, seq),
                    process: id,
                    process_name: name.clone(),
                    reason: format!(
                        "{name}{port}: no activity observed for {}. {}",
                        human_duration(silent_ms),
                        memory_estimate(entry.info.metrics)
                    ),
                    created_at_ms: now,
                    quiet_since_ms: Some(last_activity),
                };
                inner.counter = seq;
                inner.entries[i].info.status = Status::Stale;
                inner.decisions.push(decision);
                changed = true;
            } else if !stale && has_decision {
                inner.entries[i].info.status = Status::Running;
                drop_decisions_for(&mut inner, &id);
                changed = true;
            } else if !stale && inner.entries[i].info.status == Status::Stale {
                inner.entries[i].info.status = Status::Running;
                changed = true;
            }
        }

        // Forget exited processes after a day, and cap how many we remember.
        let before = inner.entries.len();
        let day_ago = now.saturating_sub(24 * 60 * 60 * 1000);
        inner.entries.retain(|e| {
            e.info.status.is_alive()
                || e.info.last_output_ms.unwrap_or(0).max(e.info.started_at_ms) >= day_ago
        });
        let dead = inner
            .entries
            .iter()
            .filter(|e| !e.info.status.is_alive())
            .count();
        for _ in 0..dead.saturating_sub(30) {
            if let Some(i) = inner.entries.iter().position(|e| !e.info.status.is_alive()) {
                inner.entries.remove(i);
            }
        }
        changed |= inner.entries.len() != before;

        // Unmanaged: dev-looking listeners that we did not start.
        let own_pid = std::process::id();
        let mut by_pid: HashMap<u32, Vec<u16>> = HashMap::new();
        for (pid, port) in &listeners {
            if !managed_pids.contains(pid) && *pid != own_pid {
                by_pid.entry(*pid).or_default().push(*port);
            }
        }
        let mut unmanaged = Vec::new();
        let mut server_pids = managed_pids;
        for (pid, mut ports) in by_pid {
            let Some(proc_) = sys.process(Pid::from_u32(pid)) else {
                continue;
            };
            let exe = proc_.name().to_string_lossy().to_string();
            if !looks_like_dev_server(&exe) {
                continue;
            }
            ports.sort_unstable();
            ports.dedup();
            let tree = descendants(&children, pid);
            let (cpu, rss) = tree_usage(sys, &tree, &cpu_advanced);
            server_pids.extend(&tree);
            let cwd = proc_
                .cwd()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let kind = ProcessKind::from_exe(&exe);
            let (repo, branch) = find_repo(Path::new(&cwd));
            let executable = proc_.exe().map(|p| p.to_string_lossy().into_owned());
            let command: Vec<String> = proc_
                .cmd()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let app_bundle = executable
                .as_deref()
                .and_then(program_app)
                .or_else(|| command.iter().find_map(|arg| program_app(arg)));
            let launcher_app = ancestor_app(sys, Pid::from_u32(pid));
            let parent_executable = proc_
                .parent()
                .and_then(|parent| sys.process(parent))
                .and_then(|parent| parent.exe())
                .map(|exe| exe.to_string_lossy().into_owned());
            let app = owning_app(
                executable.as_deref(),
                parent_executable.as_deref(),
                repo.is_some(),
            );
            let label = app
                .as_deref()
                .or(app_bundle.as_deref())
                .and_then(|path| Path::new(path).file_stem())
                .map(|name| name.to_string_lossy().into_owned())
                .or_else(|| {
                    repo.as_deref()
                        .and_then(Path::file_name)
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| kind.label().to_string());
            unmanaged.push(ProcessInfo {
                agent: None,
                id: ProcessId(format!("pid:{pid}:{}", proc_.start_time())),
                name: format!("{label}:{}", ports[0]),
                kind,
                origin: Origin::Unmanaged,
                recognized: false,
                status: Status::Running,
                command,
                cwd,
                executable,
                app_bundle,
                launcher_app,
                app,
                repo: repo.map(|r| r.to_string_lossy().into_owned()),
                project: None,
                branch,
                owner: None,
                pid: Some(pid),
                ports,
                started_at_ms: proc_.start_time() * 1000,
                last_output_ms: None,
                log_path: None,
                metrics: Some(Metrics {
                    cpu_percent: cpu,
                    memory_bytes: rss,
                }),
                job: false,
                peak: None,
                ended_at_ms: None,
            });
        }
        unmanaged.sort_by(|a, b| a.ports.cmp(&b.ports));
        inner.unmanaged = unmanaged;
        sampler.server_pids = server_pids;
        let live_recognized: Vec<_> = inner
            .recognized_processes
            .iter()
            .filter(|id| {
                let mut parts = id.0.split(':');
                let _ = parts.next();
                let pid = parts.next().and_then(|pid| pid.parse::<u32>().ok());
                let start = parts.next().and_then(|start| start.parse::<u64>().ok());
                pid.zip(start).is_some_and(|(pid, start)| {
                    sys.process(Pid::from_u32(pid))
                        .is_some_and(|process| process.start_time() == start)
                })
            })
            .cloned()
            .collect();
        inner.recognized_processes = live_recognized;

        sync_attention(&self.hooks, &mut inner);
        if changed
            || (activity_changed && now.saturating_sub(inner.last_activity_saved_ms) >= 30_000)
        {
            inner.last_activity_saved_ms = now;
            save(&inner);
        }
    }
}

// ---- helpers --------------------------------------------------------------

fn memory_estimate(metrics: Option<Metrics>) -> String {
    match metrics {
        Some(m) if m.memory_bytes > 0 => format!(
            "About {:.0} MB RAM in its process tree could be freed by stopping it.",
            m.memory_bytes as f64 / 1_048_576.0
        ),
        _ => "Stop it to release its resources?".into(),
    }
}

/// How many workloads to keep, by CPU and by memory each.
const WORKLOAD_LIMIT: usize = 12;
const MAX_STOPPED_WORKLOADS: usize = 20;

fn find_workloads(
    sys: &System,
    cpu_advanced: &HashSet<u32>,
    memory: &HashMap<u32, u64>,
) -> Vec<workloads::Found> {
    // SAFETY: getuid and getpgrp have no preconditions.
    let (uid, own_group) = unsafe { (libc::getuid(), libc::getpgrp() as u32) };
    let names: Vec<(u32, String, Option<String>, bool)> = sys
        .processes()
        .iter()
        .map(|(pid, p)| {
            let name = p.name().to_string_lossy().into_owned();
            let command: Vec<String> = p
                .cmd()
                .iter()
                .take(2)
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let agent = workloads::agent_label(&name, &command).is_some();
            (
                pid.as_u32(),
                name,
                p.exe().map(|e| e.to_string_lossy().into_owned()),
                agent,
            )
        })
        .collect();
    let procs: Vec<workloads::Proc> = names
        .iter()
        .filter_map(|(pid, name, exe, agent)| {
            let process = sys.process(Pid::from_u32(*pid))?;
            let info = usage::bsd_info(*pid)?;
            Some(workloads::Proc {
                pid: *pid,
                parent: process.parent().map(|p| p.as_u32()),
                pgid: info.pgid,
                mine: info.uid == uid,
                name,
                exe: exe.as_deref(),
                agent: *agent,
                started_at_s: process.start_time(),
                cpu_percent: if cpu_advanced.contains(pid) {
                    process.cpu_usage()
                } else {
                    0.0
                },
                memory_bytes: memory.get(pid).copied().unwrap_or(0),
            })
        })
        .collect();
    workloads::find(&procs, own_group)
}

/// The heaviest workloads by memory and by CPU.
fn heaviest(found: &[workloads::Found]) -> Vec<&workloads::Found> {
    let mut by_memory: Vec<&workloads::Found> = found.iter().collect();
    by_memory.sort_by_key(|w| std::cmp::Reverse(w.memory_bytes));
    let mut by_cpu: Vec<&workloads::Found> = found.iter().filter(|w| w.cpu_percent > 0.0).collect();
    by_cpu.sort_by(|a, b| b.cpu_percent.total_cmp(&a.cpu_percent));
    let mut keep: Vec<&workloads::Found> = by_memory.into_iter().take(WORKLOAD_LIMIT).collect();
    for w in by_cpu.into_iter().take(WORKLOAD_LIMIT) {
        if !keep.iter().any(|k| std::ptr::eq(*k, w)) {
            keep.push(w);
        }
    }
    keep
}

/// The agent a workload ran under, or else the app: walk up from the process
/// that started it.
fn workload_starter(sys: &System, origin: u32) -> Option<String> {
    let mut current = sys.process(Pid::from_u32(origin))?.parent();
    let mut app = None;
    for _ in 0..64 {
        let Some(pid) = current.filter(|p| p.as_u32() > 1) else {
            break;
        };
        let process = sys.process(pid)?;
        let command: Vec<String> = process
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        if let Some(agent) = workloads::agent_label(&process.name().to_string_lossy(), &command) {
            return Some(agent.to_string());
        }
        if app.is_none() {
            app = process
                .exe()
                .and_then(|e| program_app(&e.to_string_lossy()))
                .map(|bundle| pinch_proto::app_name(&bundle).to_string());
        }
        current = process.parent().filter(|parent| *parent != pid);
    }
    app
}

fn describe_workload(
    sys: &System,
    found: &workloads::Found,
    id: String,
    started_by: Option<String>,
) -> Workload {
    let process = sys.process(Pid::from_u32(found.representative));
    let command: Vec<String> = process
        .map(|p| {
            p.cmd()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let fallback = process.map_or_else(String::new, |p| p.name().to_string_lossy().into_owned());
    let cwd = process
        .and_then(|p| p.cwd())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (repo, branch) = if cwd.is_empty() {
        (None, None)
    } else {
        find_repo(Path::new(&cwd))
    };
    let project = repo
        .as_deref()
        .and_then(project_root)
        .map(|p| p.to_string_lossy().into_owned());
    Workload {
        id,
        name: workloads::command_name(&command, &fallback),
        command,
        cwd,
        repo: repo.map(|r| r.to_string_lossy().into_owned()),
        project,
        branch,
        started_by,
        process: None,
        process_count: found.pids.len() as u32,
        cpu_percent: found.cpu_percent,
        memory_bytes: found.memory_bytes,
        started_at_ms: found.started_at_s * 1000,
    }
}

fn stopped_workloads_path() -> PathBuf {
    home().join("stopped-workloads.json")
}

fn save_stopped_workloads(stopped: &[StoppedWorkload]) {
    if let Ok(bytes) = serde_json::to_vec_pretty(stopped) {
        let _ = fs::write(stopped_workloads_path(), bytes);
    }
}

fn state_path() -> PathBuf {
    home().join("state.json")
}

fn save(inner: &Inner) {
    let path = state_path();
    let tmp = path.with_extension("json.tmp");
    let mut entries = inner.entries.clone();
    for entry in &mut entries {
        entry.pending_decision = inner
            .decisions
            .iter()
            .find(|d| d.process == entry.info.id)
            .cloned();
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&entries)
        && fs::write(&tmp, bytes).is_ok()
    {
        let _ = fs::rename(&tmp, &path);
    }
}

fn settings_path() -> PathBuf {
    home().join("settings.json")
}

fn job_runs_path() -> PathBuf {
    home().join("job-runs.json")
}

/// How many projects' job runs to remember.
const MAX_JOB_RUNS: usize = 200;

/// A job that exited on its own, with at least one usage sample.
fn completed_run(info: &ProcessInfo, code: Option<i32>, now: u64) -> Option<JobRun> {
    if !info.job {
        return None;
    }
    Some(JobRun {
        project: info.project.clone().unwrap_or_else(|| info.cwd.clone()),
        name: info.name.clone(),
        command: info.command.clone(),
        peak: info.peak?,
        duration_ms: now.saturating_sub(info.started_at_ms),
        exit_code: code?,
        finished_at_ms: now,
    })
}

/// Keep one run per project and job name: the latest that exited 0, or the
/// latest failure while none has. A failure can stop early, so it would
/// understate what the next run costs.
fn record_job_run(runs: &mut Vec<JobRun>, run: JobRun) {
    let same = |r: &JobRun| r.project == run.project && r.name == run.name;
    if run.exit_code != 0 && runs.iter().any(|r| same(r) && r.exit_code == 0) {
        return;
    }
    runs.retain(|r| !same(r));
    runs.push(run);
    let excess = runs.len().saturating_sub(MAX_JOB_RUNS);
    runs.drain(..excess);
}

fn save_job_runs(runs: &[JobRun]) {
    let path = job_runs_path();
    let tmp = path.with_extension("json.tmp");
    if let Ok(bytes) = serde_json::to_vec_pretty(runs)
        && fs::write(&tmp, bytes).is_ok()
    {
        let _ = fs::rename(&tmp, &path);
    }
}

/// Processes marked as expected until they exit, in `recognized.json`.
#[derive(Serialize, Deserialize)]
struct RecognizedRules {
    #[serde(default)]
    processes: Vec<ProcessId>,
}

fn load_recognized(path: &Path) -> Vec<ProcessId> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RecognizedRules>(&bytes).ok())
        .map_or_else(Vec::new, |rules| rules.processes)
}

fn save_recognized(path: &Path, processes: &[ProcessId]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let rules = RecognizedRules {
        processes: processes.to_vec(),
    };
    fs::write(&tmp, serde_json::to_vec_pretty(&rules)?)
        .and_then(|()| fs::rename(&tmp, path))
        .with_context(|| format!("could not save recognition rules to {}", path.display()))
}

fn sync_attention(hooks: &Hooks, inner: &mut Inner) {
    let ids: Vec<String> = inner.decisions.iter().map(|d| d.id.clone()).collect();
    if ids != inner.last_decisions {
        inner.last_decisions = ids;
        (hooks.decisions_changed)(&inner.decisions);
    }
}

fn drop_decisions_for(inner: &mut Inner, id: &ProcessId) {
    inner.decisions.retain(|d| &d.process != id);
}

fn find_managed(inner: &Inner, target: &str) -> Option<usize> {
    let port: Option<u16> = target.parse().ok();
    let matches = |e: &Entry| {
        e.info.name == target
            || e.info.id.0 == target
            || port.is_some_and(|p| e.info.ports.contains(&p))
    };
    // Prefer a live match so a dead entry never shadows a running one.
    inner
        .entries
        .iter()
        .rposition(|e| e.info.status.is_alive() && matches(e))
        .or_else(|| inner.entries.iter().rposition(matches))
}

fn find_unmanaged(inner: &Inner, target: &str) -> Option<ProcessInfo> {
    let port: Option<u16> = target.parse().ok();
    inner
        .unmanaged
        .iter()
        .find(|u| {
            u.name == target || u.id.0 == target || port.is_some_and(|p| u.ports.contains(&p))
        })
        .cloned()
}

fn repo_key(cwd: &str) -> String {
    find_repo(Path::new(cwd))
        .0
        .map_or_else(|| cwd.to_string(), |r| r.to_string_lossy().into_owned())
}

fn repo_key_of(info: &ProcessInfo) -> String {
    info.repo.clone().unwrap_or_else(|| info.cwd.clone())
}

/// Walk up to the directory holding `.git` and read the branch from HEAD
/// (also works in worktrees, where `.git` is a file pointing at the real one).
fn find_repo(start: &Path) -> (Option<PathBuf>, Option<String>) {
    for dir in start.ancestors() {
        let git = dir.join(".git");
        if !git.exists() {
            continue;
        }
        let git_dir = if git.is_file() {
            fs::read_to_string(&git)
                .ok()
                .and_then(|s| {
                    s.trim()
                        .strip_prefix("gitdir:")
                        .map(|p| PathBuf::from(p.trim()))
                })
                .map(|p| if p.is_absolute() { p } else { dir.join(p) })
        } else {
            Some(git)
        };
        let branch = git_dir
            .and_then(|g| fs::read_to_string(g.join("HEAD")).ok())
            .and_then(|head| {
                head.trim()
                    .strip_prefix("ref: refs/heads/")
                    .map(str::to_owned)
            });
        return (Some(dir.to_path_buf()), branch);
    }
    (None, None)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn is_same_process(sys: &System, entry: &Entry) -> bool {
    let Some(pid) = entry.info.pid else {
        return false;
    };
    match sys.process(Pid::from_u32(pid)) {
        Some(p) => entry.start_time_s == 0 || p.start_time() == entry.start_time_s,
        None => false,
    }
}

fn children_map(sys: &System) -> HashMap<u32, Vec<u32>> {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, process) in sys.processes() {
        if let Some(parent) = process.parent() {
            map.entry(parent.as_u32()).or_default().push(pid.as_u32());
        }
    }
    map
}

fn descendants(children: &HashMap<u32, Vec<u32>>, root: u32) -> HashSet<u32> {
    let mut seen = HashSet::from([root]);
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        for &child in children.get(&pid).into_iter().flatten() {
            if seen.insert(child) {
                stack.push(child);
            }
        }
    }
    seen
}

fn tree_usage(sys: &System, tree: &HashSet<u32>, cpu_advanced: &HashSet<u32>) -> (f32, u64) {
    tree.iter()
        .filter_map(|pid| sys.process(Pid::from_u32(*pid)))
        .fold((0.0, 0), |(cpu, memory), p| {
            let pid = p.pid().as_u32();
            (
                cpu + if cpu_advanced.contains(&pid) {
                    p.cpu_usage()
                } else {
                    0.0
                },
                // Resident size drops when macOS compresses idle pages, which
                // would understate a job's cost beside the usage list.
                memory + usage::footprint(pid).unwrap_or_else(|| p.memory()),
            )
        })
}

fn looks_like_dev_server(exe: &str) -> bool {
    let lower = exe.to_lowercase();
    lower.starts_with("python")
        || matches!(
            lower.as_str(),
            "node"
                | "bun"
                | "deno"
                | "ruby"
                | "php"
                | "uvicorn"
                | "gunicorn"
                | "next-server"
                | "vite"
        )
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// SIGTERM the whole process group, and SIGKILL it if it hasn't gone in 5s.
fn terminate_group(pid: u32) {
    terminate_groups(vec![pid]);
}

/// SIGTERM process groups, and SIGKILL those still present after 5s.
fn terminate_groups(groups: Vec<u32>) {
    for pgid in &groups {
        // SAFETY: plain signal delivery to a verified process group.
        unsafe { libc::killpg(*pgid as i32, libc::SIGTERM) };
    }
    std::thread::spawn(move || {
        let present = |pgid: &u32| group_alive(*pgid);
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(50));
            if !groups.iter().any(present) {
                return;
            }
        }
        for pgid in groups.iter().filter(|g| present(g)) {
            // SAFETY: as above; the group ignored SIGTERM for 5s.
            unsafe { libc::killpg(*pgid as i32, libc::SIGKILL) };
        }
    });
}

fn group_alive(pgid: u32) -> bool {
    // SAFETY: signal 0 only checks that the group has a process we may signal.
    unsafe { libc::killpg(pgid as i32, 0) == 0 }
}

fn tail_lines(path: &Path, n: usize) -> std::io::Result<String> {
    const WINDOW: u64 = 256 * 1024;
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(WINDOW);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably cut mid-line
    }
    let skip = lines.len().saturating_sub(n);
    Ok(lines[skip..].join("\n"))
}

pub fn human_duration(ms: u64) -> String {
    if ms < 60_000 {
        return format!("{}s", ms / 1000);
    }
    let mins = ms / 60_000;
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

fn ancestor_app(sys: &System, pid: Pid) -> Option<String> {
    let mut current = sys.process(pid)?.parent()?;
    for _ in 0..64 {
        let process = sys.process(current)?;
        if let Some(bundle) = process
            .exe()
            .and_then(|p| program_app(&p.to_string_lossy()))
        {
            return Some(bundle);
        }
        let parent = process.parent()?;
        if parent == current {
            break;
        }
        current = parent;
    }
    None
}

/// The installed app that runs a discovered server itself: the server's
/// executable or its direct parent's is inside the app. A terminal or editor
/// puts a shell between itself and what you run, and a process inside a
/// repository is someone's project. Runtimes are no app: bundles outside an
/// Applications folder, like the `Python.app` inside `Python3.framework`, and
/// Xcode's developer tools (see [`program_app`]).
fn owning_app(executable: Option<&str>, parent: Option<&str>, in_repo: bool) -> Option<String> {
    if in_repo {
        return None;
    }
    [executable, parent]
        .into_iter()
        .flatten()
        .filter_map(program_app)
        .find(|bundle| pinch_proto::is_installed_app(bundle))
}

/// The app a program path belongs to. Xcode's developer tools, which include
/// `/usr/bin/python3`, belong to no app: a server they run is not Xcode's.
pub(crate) fn program_app(path: &str) -> Option<String> {
    if path.contains(".app/Contents/Developer/") {
        return None;
    }
    app_bundle_path(path)
}

pub(crate) fn app_bundle_path(path: &str) -> Option<String> {
    if !Path::new(path).is_absolute() {
        return None;
    }
    Path::new(path)
        .ancestors()
        .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
        .last()
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn discovered_processes_cannot_be_stopped_by_name_id_or_port() {
        let info: ProcessInfo = serde_json::from_value(serde_json::json!({
            "id": "pid:999999:123", "name": "node:3000", "kind": "node",
            "origin": "unmanaged", "status": {"state": "running"},
            "command": [], "cwd": "", "repo": null, "branch": null,
            "owner": null, "pid": 999999, "ports": [3000], "started_at_ms": 123000,
            "last_output_ms": null, "log_path": null, "metrics": null
        }))
        .unwrap();
        let engine = Engine {
            inner: Mutex::new(Inner {
                entries: vec![],
                decisions: vec![],
                unmanaged: vec![info],
                recognized_processes: vec![],
                recognized_path: PathBuf::new(),
                system_metrics: SystemMetrics::default(),
                apps: Vec::new(),
                job_runs: Vec::new(),
                settings: Settings::default(),
                workloads: Vec::new(),
                strain: None,
                stopped_workloads: Vec::new(),
                counter: 0,
                last_decisions: Vec::new(),
                last_activity_saved_ms: 0,
            }),
            sampler: Mutex::new(Sampler {
                sys: System::new(),
                cpu_totals: HashMap::new(),
                system_sampled_at: None,
                server_pids: HashSet::new(),
                strain: StrainTracker::default(),
                workloads: HashMap::new(),
            }),
            cfg: Config {
                stale_after: Duration::from_secs(3600),
            },
            hooks: Hooks::default(),
            disk: Disk::new(Roots::from_env()),
        };
        for target in ["node:3000", "pid:999999:123", "3000"] {
            assert!(
                engine
                    .stop(target)
                    .unwrap_err()
                    .to_string()
                    .contains("read-only")
            );
        }
        let confirmed = engine.snapshot().processes[0].clone();
        assert!(engine.stop_discovered(&confirmed).is_err());
        let mut wrong_id = confirmed;
        wrong_id.id = ProcessId("node:3000".into());
        assert!(engine.stop_discovered(&wrong_id).is_err());
        assert_eq!(engine.snapshot().processes.len(), 1);

        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
            true,
            refresh_kind(),
        );
        let live = sys.process(Pid::from_u32(pid)).unwrap();
        let mut reviewed = engine.snapshot().processes[0].clone();
        reviewed.id = ProcessId(format!("pid:{pid}:{}", live.start_time()));
        reviewed.pid = Some(pid);
        reviewed.started_at_ms = live.start_time() * 1000;
        reviewed.command = live
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        reviewed.executable = live.exe().map(|p| p.to_string_lossy().into_owned());
        reviewed.cwd = live
            .cwd()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        engine.lock().unmanaged = vec![reviewed.clone()];
        let mut changed = reviewed.clone();
        changed.command.push("changed".into());
        assert!(engine.stop_discovered(&changed).is_err());
        assert!(child.try_wait().unwrap().is_none());
        engine.stop_discovered(&reviewed).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("confirmed process did not terminate");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn discovered(
        pid: u32,
        executable: &str,
        launcher_app: &str,
        repo: Option<&str>,
    ) -> ProcessInfo {
        serde_json::from_value(serde_json::json!({
            "id": format!("pid:{pid}:1"), "name": format!("node:{pid}"), "kind": "node",
            "origin": "unmanaged", "status": {"state": "running"}, "command": [], "cwd": "/",
            "executable": executable, "launcher_app": launcher_app, "repo": repo,
            "branch": null, "owner": null, "pid": pid, "ports": [pid as u16],
            "started_at_ms": 1000, "last_output_ms": null, "log_path": null, "metrics": null
        }))
        .unwrap()
    }

    fn engine_with(unmanaged: Vec<ProcessInfo>, recognized_path: PathBuf) -> Engine {
        Engine {
            inner: Mutex::new(Inner {
                entries: vec![],
                decisions: vec![],
                unmanaged,
                recognized_processes: vec![],
                recognized_path,
                system_metrics: SystemMetrics::default(),
                apps: Vec::new(),
                job_runs: Vec::new(),
                settings: Settings::default(),
                workloads: Vec::new(),
                strain: None,
                stopped_workloads: Vec::new(),
                counter: 0,
                last_decisions: Vec::new(),
                last_activity_saved_ms: 0,
            }),
            sampler: Mutex::new(Sampler {
                sys: System::new(),
                cpu_totals: HashMap::new(),
                system_sampled_at: None,
                server_pids: HashSet::new(),
                strain: StrainTracker::default(),
                workloads: HashMap::new(),
            }),
            cfg: Config {
                stale_after: Duration::from_secs(3600),
            },
            hooks: Hooks::default(),
            disk: Disk::new(Roots::from_env()),
        }
    }

    #[test]
    fn only_jobs_that_finish_on_their_own_are_remembered() {
        let mut job = discovered(1, "/bin/sh", "", Some("/repos/web"));
        job.origin = Origin::Managed;
        job.name = "e2e".into();
        job.project = Some("/repos/web".into());
        job.peak = Some(Metrics {
            cpu_percent: 400.0,
            memory_bytes: 8 << 30,
        });
        let mut server = job.clone();
        server.job = false;
        job.job = true;

        assert!(completed_run(&server, Some(0), 61_000).is_none());
        assert!(
            completed_run(&job, None, 61_000).is_none(),
            "stopped or killed"
        );
        let run = completed_run(&job, Some(1), 61_000).unwrap();
        assert_eq!((run.exit_code, run.duration_ms), (1, 60_000));
        assert_eq!(run.project, "/repos/web");

        let mut runs = Vec::new();
        record_job_run(&mut runs, run.clone());
        let mut other = run.clone();
        other.project = "/repos/api".into();
        record_job_run(&mut runs, other);
        let mut rerun = run.clone();
        rerun.exit_code = 0;
        record_job_run(&mut runs, rerun);
        assert_eq!(runs.len(), 2, "one run per project and name");
        assert_eq!(runs[1].project, "/repos/web");
        assert_eq!(runs[1].exit_code, 0, "a success replaces a failure");
        let mut fast_failure = run;
        fast_failure.duration_ms = 5_000;
        record_job_run(&mut runs, fast_failure);
        assert_eq!(runs[1].exit_code, 0, "a failure never replaces a success");
        assert_eq!(runs[1].duration_ms, 60_000);

        job.peak = None;
        assert!(
            completed_run(&job, Some(0), 61_000).is_none(),
            "never sampled"
        );
    }

    #[test]
    fn recognition_lasts_until_the_process_exits() {
        let dir = std::env::temp_dir().join(format!("pinch-recognized-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recognized.json");
        let ghostty = "/Applications/Ghostty.app";
        let scratch = discovered(7265, "/opt/homebrew/bin/node", ghostty, None);
        let project = discovered(3000, "/opt/homebrew/bin/node", ghostty, Some("/repos/web"));
        let engine = engine_with(vec![scratch.clone(), project.clone()], path.clone());
        engine.recognize(&project).unwrap();
        engine.recognize(&project).unwrap();
        let snapshot = engine.snapshot().processes;
        assert!(snapshot[1].recognized);
        assert!(
            !snapshot[0].recognized,
            "rules cover one process, not its launcher"
        );
        assert_eq!(load_recognized(&path), vec![project.id.clone()]);
        let mut restarted = project.clone();
        restarted.id = ProcessId("pid:3000:2".into());
        let restored = engine_with(vec![scratch.clone(), restarted], path.clone());
        restored.lock().recognized_processes = load_recognized(&path);
        assert!(!restored.snapshot().processes[1].recognized);
        engine.unrecognize(&project).unwrap();
        assert!(!engine.snapshot().processes[1].recognized);
        assert!(load_recognized(&path).is_empty());
        let missing = discovered(9999, "/node", ghostty, None);
        assert!(engine.recognize(&missing).is_err());
        assert!(engine.unrecognize(&missing).is_err());
        // App rules from earlier versions are dropped; process rules remain.
        fs::write(
            &path,
            r#"{"apps":[{"path":"/Applications/Raycast.app","recognized_at_ms":1}],"processes":["pid:3000:1"]}"#,
        )
        .unwrap();
        assert_eq!(load_recognized(&path), vec![project.id.clone()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn servers_belong_to_the_installed_app_that_runs_them() {
        let raycast = "/Applications/Raycast.app/Contents/MacOS/Raycast";
        let node = "/opt/homebrew/bin/node";
        // Raycast starts node itself; a terminal puts a shell in between.
        assert_eq!(
            owning_app(Some(node), Some(raycast), false).as_deref(),
            Some("/Applications/Raycast.app")
        );
        assert_eq!(owning_app(Some(node), Some("/bin/zsh"), false), None);
        assert_eq!(owning_app(Some(node), Some(raycast), true), None);
        let helper = format!(
            "{}/Applications/Pinch.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper",
            std::env::var("HOME").unwrap()
        );
        let pinch = format!("{}/Applications/Pinch.app", std::env::var("HOME").unwrap());
        assert_eq!(owning_app(Some(&helper), Some(raycast), false), Some(pinch));
        assert_eq!(
            owning_app(
                Some("/tmp/Applications/Other.app/Contents/MacOS/Other"),
                None,
                false
            ),
            None
        );
        let python = "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework/Versions/3.9/Resources/Python.app/Contents/MacOS/Python";
        assert_eq!(owning_app(Some(python), Some("/bin/zsh"), false), None);
        let xcode_python = "/Applications/Xcode.app/Contents/Developer/Library/Frameworks/Python3.framework/Versions/3.9/Resources/Python.app/Contents/MacOS/Python";
        assert_eq!(
            owning_app(Some(xcode_python), Some("/bin/zsh"), false),
            None
        );
        assert_eq!(owning_app(Some(node), Some(xcode_python), false), None);
        assert_eq!(
            owning_app(
                Some("/Applications/Xcode.app/Contents/MacOS/Xcode"),
                None,
                false
            )
            .as_deref(),
            Some("/Applications/Xcode.app")
        );
    }

    #[test]
    fn identifies_outer_app_bundle_including_helpers() {
        assert_eq!(
            app_bundle_path("/Applications/Raycast.app/Contents/MacOS/node"),
            Some("/Applications/Raycast.app".into())
        );
        assert_eq!(
            app_bundle_path(
                "/Applications/Example.app/Contents/Frameworks/Helper.app/Contents/MacOS/node"
            ),
            Some("/Applications/Example.app".into())
        );
        assert_eq!(app_bundle_path("/opt/homebrew/bin/node"), None);
        assert_eq!(app_bundle_path("--app=/Applications/Raycast.app"), None);
        assert_eq!(
            program_app("/Applications/Xcode.app/Contents/Developer/usr/bin/python3"),
            None
        );
    }
}
