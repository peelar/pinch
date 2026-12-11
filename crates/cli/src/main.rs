//! `pinch`: the CLI agents use to start, find, inspect and stop dev servers
//! and jobs such as test suites.

mod setup;

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use pinch_client::{now_ms, project_root, request_autostart};
use pinch_proto::{
    AgentMetadata, AgentTool, AppUsage, Decision, DecisionAnswer, DiskReport, Harness, JobRun,
    Leftover, LeftoverKind, MemoryPressure, Origin, ProcessInfo, Request, Response, Settings,
    Spawn, Status, StoppedWorkload, Strain, StrainCause, SystemMetrics, Workload,
};

#[derive(Parser)]
#[command(
    name = "pinch",
    version,
    about = "Keeps coding agents from wasting resources on duplicate and forgotten dev servers"
)]
struct Cli {
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Attribution {
    /// Agent harness; use terminal for a manual start. Can also set PINCH_HARNESS.
    #[arg(long)]
    harness: Option<Harness>,
    /// Conversation/session ID (or PINCH_THREAD_ID; Codex also reads CODEX_THREAD_ID).
    #[arg(long)]
    thread_id: Option<String>,
    /// Agent/subagent ID within a conversation (or PINCH_AGENT_ID).
    #[arg(long)]
    agent_id: Option<String>,
}

impl Attribution {
    fn resolve(self) -> Result<AgentMetadata> {
        let harness = match self.harness {
            Some(harness) => harness,
            None => std::env::var("PINCH_HARNESS").ok()
                .context("--harness is required (or set PINCH_HARNESS); use codex, claude-code, or terminal for manual starts")?
                .parse::<Harness>().map_err(anyhow::Error::msg)?,
        };
        Ok(AgentMetadata {
            harness,
            thread_id: self
                .thread_id
                .or_else(|| std::env::var("PINCH_THREAD_ID").ok())
                .or_else(|| {
                    (harness == Harness::Codex)
                        .then(|| std::env::var("CODEX_THREAD_ID").ok())
                        .flatten()
                })
                .filter(|v| !v.trim().is_empty()),
            agent_id: self
                .agent_id
                .or_else(|| std::env::var("PINCH_AGENT_ID").ok())
                .filter(|v| !v.trim().is_empty()),
        })
    }
}

#[derive(Subcommand)]
enum Command {
    /// Start a process unless an equivalent one is already running in this repo.
    Ensure {
        /// Name to register it under, e.g. `web`.
        #[arg(long)]
        name: String,
        /// Who is starting it (defaults to $PINCH_OWNER).
        #[arg(long)]
        owner: Option<String>,
        #[command(flatten)]
        attribution: Attribution,
        /// Runs to completion, like a test suite, instead of serving a port.
        #[arg(long)]
        job: bool,
        /// Block until it is listening on a port, or until a job finishes.
        #[arg(long)]
        wait: bool,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Start a process unconditionally (fails if the name is taken).
    Run {
        #[arg(long)]
        name: String,
        #[arg(long)]
        owner: Option<String>,
        #[command(flatten)]
        attribution: Attribution,
        /// Runs to completion, like a test suite, instead of serving a port.
        #[arg(long)]
        job: bool,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// List managed and discovered processes.
    Ps,
    /// Show how busy the computer is: running jobs, the biggest processes
    /// Pinch did not start, what this project's jobs cost in their last
    /// successful run, and whether the user lets agents wait for each other.
    Load,
    /// Show a process's logs.
    Logs {
        /// Name, id, or port.
        name: String,
        #[arg(long, default_value_t = 100)]
        tail: usize,
        #[arg(long, short)]
        follow: bool,
        /// Only show lines containing this text.
        #[arg(long)]
        grep: Option<String>,
    },
    /// Stop a registered process and everything it spawned.
    Stop { name: String },
    /// Stop and start again with the same command.
    Restart { name: String },
    /// Block until a server is listening on a port, or until a job finishes.
    Wait {
        /// Name or id; use the id for another agent's process.
        name: String,
        /// Defaults to 60 for servers; jobs wait until they finish.
        #[arg(long)]
        timeout_secs: Option<u64>,
    },
    /// List decisions waiting for confirmation.
    Inbox,
    /// Answer a pending decision.
    Answer {
        decision: String,
        #[arg(value_parser = ["kill", "keep"])]
        answer: String,
    },
    /// Show what coding agents left on disk (worktrees, scratch folders,
    /// containers) and what Pinch can safely delete.
    Disk {
        #[command(subcommand)]
        action: Option<DiskAction>,
        /// Scan again and wait for it, instead of showing the last scan.
        #[arg(long)]
        refresh: bool,
        /// Also list everything Pinch keeps, with the reason.
        #[arg(long)]
        all: bool,
    },
    /// Print how agents should use pinch, for this version.
    Guide,
    /// Quit the engine (managed processes keep running).
    Quit,
    /// Detect agent harnesses and install the pinch skill.
    Setup {
        /// Install for every detected harness without asking.
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum DiskAction {
    /// Delete leftovers that `disk` lists. Each is checked again first:
    /// worktrees go through `git worktree remove` and keep their branch,
    /// folders go to the Trash, and containers keep their volumes.
    Delete {
        /// Leftovers by path or container name, as `disk` prints them.
        #[arg(required_unless_present = "all")]
        ids: Vec<String>,
        /// Every leftover the last scan found safe to delete.
        #[arg(long)]
        all: bool,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{}: {e:#}", pinch_client::installation::cli_name());
        std::process::exit(1);
    }
}

fn call(req: Request) -> Result<Response> {
    match request_autostart(&req)? {
        Response::Error { message } => bail!("{message}"),
        other => Ok(other),
    }
}

fn spawn_request(
    name: String,
    owner: Option<String>,
    attribution: Attribution,
    job: bool,
    command: Vec<String>,
) -> Result<Spawn> {
    Ok(Spawn {
        agent: attribution.resolve()?,
        name,
        command,
        cwd: std::env::current_dir()?.to_string_lossy().into_owned(),
        owner: owner.or_else(|| std::env::var("PINCH_OWNER").ok()),
        job,
        env: std::env::vars().collect::<BTreeMap<_, _>>(),
    })
}

struct Snapshot {
    processes: Vec<ProcessInfo>,
    decisions: Vec<Decision>,
    system: SystemMetrics,
    job_runs: Vec<JobRun>,
    settings: Settings,
    /// Heaviest apps on the computer.
    apps: Vec<AppUsage>,
    /// Heaviest workloads on the computer, whoever started them.
    workloads: Vec<Workload>,
    strain: Option<Strain>,
    stopped_workloads: Vec<StoppedWorkload>,
}

fn snapshot() -> Result<Snapshot> {
    match call(Request::Snapshot)? {
        Response::Snapshot {
            processes,
            decisions,
            system,
            job_runs,
            settings,
            apps,
            workloads,
            strain,
            stopped_workloads,
            ..
        } => Ok(Snapshot {
            processes,
            decisions,
            system,
            job_runs,
            settings,
            apps,
            workloads,
            strain,
            stopped_workloads,
        }),
        other => bail!("unexpected reply: {other:?}"),
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let json = cli.json;
    if !matches!(cli.command, Command::Setup { .. } | Command::Guide) {
        setup::first_run(json);
    }
    match cli.command {
        Command::Ensure {
            name,
            owner,
            attribution,
            job,
            wait,
            command,
        } => {
            let spawn = spawn_request(name, owner, attribution, job, command)?;
            let Response::Ensured {
                process,
                already_running,
            } = call(Request::Ensure(spawn))?
            else {
                bail!("unexpected reply");
            };
            if wait && process.job {
                if !json {
                    let verb = if already_running {
                        "already running, waiting for it"
                    } else {
                        "started, waiting for it to finish"
                    };
                    println!("{verb}: {}", describe(&process));
                }
                std::process::exit(report_wait(wait_for(&process.id.0, None)?, json));
            }
            let process = if wait {
                match wait_for(&process.id.0, None)? {
                    Waited::Done(process) | Waited::StillRunning(process) => process,
                }
            } else {
                process
            };
            let status = if already_running {
                "already_running"
            } else {
                "started"
            };
            if json {
                print_json(&serde_json::json!({
                    "status": status,
                    "name": process.name,
                    "port": process.ports.first(),
                    "pid": process.pid,
                    "process": process,
                }));
            } else {
                let verb = match (already_running, process.job) {
                    (true, true) => "already running — wait for it instead of starting another",
                    (true, false) => "already running — one is enough",
                    (false, _) => "started",
                };
                println!("{verb}: {}", describe(&process));
                let cli = pinch_client::installation::cli_name();
                if process.job {
                    println!(
                        "  logs: {cli} logs {0}   ·   wait for it to finish: {cli} wait {0}",
                        process.id.0
                    );
                } else if !already_running && process.ports.is_empty() {
                    println!(
                        "  logs: {cli} logs {0}   ·   wait for port: {cli} wait {0}",
                        process.name
                    );
                }
            }
        }
        Command::Run {
            name,
            owner,
            attribution,
            job,
            command,
        } => {
            let Response::Process { process } = call(Request::Run(spawn_request(
                name,
                owner,
                attribution,
                job,
                command,
            )?))?
            else {
                bail!("unexpected reply");
            };
            if json {
                print_json(&process);
            } else {
                println!("started: {}", describe(&process));
            }
        }
        Command::Ps => {
            let Snapshot {
                processes, system, ..
            } = snapshot()?;
            if json {
                print_json(&processes);
            } else {
                println!("{}\n", machine_line(&system));
                for (origin, heading) in [
                    (Origin::Managed, "REGISTERED THROUGH PINCH"),
                    (Origin::Unmanaged, "DISCOVERED (READ ONLY)"),
                ] {
                    let group: Vec<_> = processes
                        .iter()
                        .filter(|p| p.origin == origin)
                        .cloned()
                        .collect();
                    if !group.is_empty() {
                        println!("{heading}");
                        if origin == Origin::Managed {
                            let mut groups = BTreeMap::<_, Vec<ProcessInfo>>::new();
                            for process in group {
                                groups.entry(process.group()).or_default().push(process);
                            }
                            for (key, entries) in groups {
                                println!("  {}", key.label());
                                print_table(&entries);
                            }
                        } else {
                            print_table(&group);
                        }
                    }
                }
                if processes.is_empty() {
                    println!("no processes");
                }
            }
        }
        Command::Load => load(json)?,
        Command::Logs {
            name,
            tail,
            follow,
            grep,
        } => logs(&name, tail, follow, grep.as_deref())?,
        Command::Stop { name } => {
            let Response::Process { process } = call(Request::Stop { name })? else {
                bail!("unexpected reply");
            };
            if json {
                print_json(&process);
            } else {
                println!("stopped: {}", process.name);
            }
        }
        Command::Restart { name } => {
            let Response::Process { process } = call(Request::Restart { name })? else {
                bail!("unexpected reply");
            };
            if json {
                print_json(&process);
            } else {
                println!("restarted: {}", describe(&process));
            }
        }
        Command::Wait { name, timeout_secs } => {
            let waited = wait_for(&name, timeout_secs.map(Duration::from_secs))?;
            std::process::exit(report_wait(waited, json));
        }
        Command::Inbox => {
            let decisions = snapshot()?.decisions;
            if json {
                print_json(&decisions);
            } else if decisions.is_empty() {
                println!("All quiet. Nothing needs your attention.");
            } else {
                for d in decisions {
                    println!("{}  {}", d.id, d.reason);
                    println!(
                        "    {} answer {} kill|keep",
                        pinch_client::installation::cli_name(),
                        d.id
                    );
                }
            }
        }
        Command::Answer { decision, answer } => {
            let answer = match answer.as_str() {
                "kill" => DecisionAnswer::Kill,
                _ => DecisionAnswer::Keep,
            };
            call(Request::Answer { decision, answer })?;
            println!("done");
        }
        Command::Disk {
            action: Some(DiskAction::Delete { ids, all }),
            ..
        } => delete(ids, all, json)?,
        Command::Disk {
            action: None,
            refresh,
            all,
        } => disk(refresh, all, json)?,
        Command::Setup { yes } => setup::run(yes)?,
        Command::Guide => print!("{GUIDE}"),
        Command::Quit => {
            if pinch_client::request(&Request::Shutdown).is_ok() {
                let deadline = Instant::now() + Duration::from_secs(5);
                while pinch_client::socket_path().exists() {
                    if Instant::now() >= deadline {
                        bail!("engine did not finish shutting down; installation was not changed");
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                println!("engine stopped (managed processes are still running)");
            } else {
                println!("engine was not running");
            }
        }
    }
    Ok(())
}

/// The agent instructions. The installed skill only points here, so they stay
/// current when Pinch updates without reinstalling the skill.
const GUIDE: &str = include_str!("guide.md");

/// Exit status when a job is still running at the timeout, as `timeout(1)` uses.
const STILL_RUNNING: i32 = 124;

enum Waited {
    /// The server is listening, or the job has finished.
    Done(ProcessInfo),
    /// The job is still running at the timeout; waiting again is safe.
    StillRunning(ProcessInfo),
}

/// The latest live match by name or id, else the latest match at all.
fn find_process(processes: Vec<ProcessInfo>, target: &str) -> Option<ProcessInfo> {
    let matches = |p: &ProcessInfo| p.name == target || p.id.0 == target;
    let live = processes
        .iter()
        .rposition(|p| p.status.is_alive() && matches(p));
    let index = live.or_else(|| processes.iter().rposition(matches))?;
    processes.into_iter().nth(index)
}

/// Servers: until listening (60 seconds by default). Jobs: until they finish.
fn wait_for(target: &str, timeout: Option<Duration>) -> Result<Waited> {
    let mut process = find_process(snapshot()?.processes, target)
        .with_context(|| format!("no process named '{target}'"))?;
    // Follow this exact process even if another one takes the same name.
    let id = process.id.0.clone();
    let timeout = timeout.or((!process.job).then_some(Duration::from_secs(60)));
    let deadline = timeout.map(|t| Instant::now() + t);
    loop {
        match (&process.status, process.job) {
            (Status::Exited { .. }, true) => return Ok(Waited::Done(process)),
            (Status::Exited { .. }, false) => bail!(
                "{} exited before listening; see `{} logs {}`",
                process.name,
                pinch_client::installation::cli_name(),
                process.id.0
            ),
            _ if !process.job && !process.ports.is_empty() => return Ok(Waited::Done(process)),
            _ => {}
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            if process.job {
                return Ok(Waited::StillRunning(process));
            }
            bail!("timed out waiting for '{target}' to listen on a port");
        }
        std::thread::sleep(Duration::from_millis(500));
        process = find_process(snapshot()?.processes, &id)
            .with_context(|| format!("'{target}' is no longer registered"))?;
    }
}

/// Print how a wait ended and return the exit status: 0 for a listening
/// server or a job that exited 0, 124 while a job is still running, else 1.
fn report_wait(waited: Waited, json: bool) -> i32 {
    let cli = pinch_client::installation::cli_name();
    let (process, status, message) = match waited {
        Waited::StillRunning(p) => {
            let message = format!(
                "still running: {} (up {}); wait again with `{cli} wait {}`",
                p.name,
                duration(now_ms().saturating_sub(p.started_at_ms)),
                p.id.0
            );
            (p, STILL_RUNNING, message)
        }
        Waited::Done(p) if !p.job => {
            let message = format!("ready: {}", describe(&p));
            (p, 0, message)
        }
        Waited::Done(p) => {
            let took = p
                .ended_at_ms
                .map(|end| format!(" after {}", duration(end.saturating_sub(p.started_at_ms))))
                .unwrap_or_default();
            let logs = format!("see `{cli} logs {} --tail 200`", p.id.0);
            let (status, message) = match p.status {
                Status::Exited { code: Some(0) } => {
                    (0, format!("finished: {} exit 0{took}", p.name))
                }
                Status::Exited { code: Some(code) } => {
                    (1, format!("failed: {} exit {code}{took}; {logs}", p.name))
                }
                _ => (
                    1,
                    format!(
                        "ended: {} without an exit code (stopped, killed, or finished while \
                         Pinch restarted); {logs}",
                        p.name
                    ),
                ),
            };
            (p, status, message)
        }
    };
    if json {
        print_json(&process);
    } else if status == 0 {
        println!("{message}");
    } else {
        eprintln!("{message}");
    }
    status
}

/// Rows of other processes in `pinch load`'s text output; JSON has them all.
const OTHER_ROWS: usize = 5;

/// `pinch load`: what an agent needs to judge whether another job fits.
fn load(json: bool) -> Result<()> {
    let mut snap = snapshot()?;
    if snap.system.cpu_percent.is_none() {
        // A freshly started engine needs two samples to measure CPU.
        std::thread::sleep(Duration::from_millis(2500));
        snap = snapshot()?;
    }
    // The engine records jobs outside a repository under their directory.
    let project = std::env::current_dir()
        .ok()
        .map(|cwd| project_root(&cwd).unwrap_or(cwd))
        .map(|p| p.to_string_lossy().into_owned());
    let running: Vec<&ProcessInfo> = snap
        .processes
        .iter()
        .filter(|p| p.job && p.status.is_alive())
        .collect();
    let mut past: Vec<&JobRun> = snap
        .job_runs
        .iter()
        .filter(|r| project.as_ref() == Some(&r.project))
        .collect();
    past.sort_by(|a, b| a.name.cmp(&b.name));
    // Pinch's own jobs and servers are already excluded from this list.
    let mut others: Vec<&AppUsage> = snap.apps.iter().collect();
    others.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes));
    let mut workloads: Vec<&Workload> = snap.workloads.iter().collect();
    workloads.sort_by_key(|w| std::cmp::Reverse(w.memory_bytes));

    if json {
        print_json(&serde_json::json!({
            "agents_wait_for_jobs": snap.settings.agents_wait_for_jobs,
            "system": snap.system,
            "strain": snap.strain,
            "running_jobs": running,
            "workloads": workloads,
            "apps": others,
            "stopped_by_user": snap.stopped_workloads,
            "project": project,
            "job_runs": past,
        }));
        return Ok(());
    }

    println!("{}", machine_line(&snap.system));
    if let Some(strain) = snap.strain {
        println!("{}", strain_line(strain));
    }
    println!("{}\n", waiting_line(snap.settings));
    println!("RUNNING JOBS (ALL AGENTS)");
    if running.is_empty() {
        println!("  none");
    } else {
        println!(
            "  {:<11} {:<14} {:>5} {:>7} {:>9} {:>6} {:>7}  WHERE",
            "ID", "NAME", "CPU", "MEM", "PEAK MEM", "UP", "LEFT"
        );
        for p in running {
            let up_ms = now_ms().saturating_sub(p.started_at_ms);
            let (cpu, mem) = p
                .metrics
                .map(|m| (format!("{:.0}%", m.cpu_percent), bytes(m.memory_bytes)))
                .unwrap_or_else(|| ("-".into(), "-".into()));
            let peak = p.peak.map_or("-".into(), |m| bytes(m.memory_bytes));
            let left = snap
                .job_runs
                .iter()
                .find(|r| Some(&r.project) == p.project.as_ref() && r.name == p.name)
                .map_or("-".into(), |r| match r.duration_ms.checked_sub(up_ms) {
                    Some(left) => format!("~{}", duration(left)),
                    None => "overdue".into(),
                });
            let place = p
                .project
                .as_deref()
                .or(p.repo.as_deref())
                .and_then(|r| r.rsplit('/').next())
                .unwrap_or("");
            let mut place = match &p.branch {
                Some(b) => format!("{place}@{b}"),
                None => place.to_string(),
            };
            if let Some(agent) = &p.agent {
                place.push_str(&format!(" · {}", agent.harness.label()));
            }
            println!(
                "  {:<11} {:<14} {:>5} {:>7} {:>9} {:>6} {:>7}  {}",
                p.id.0,
                p.name,
                cpu,
                mem,
                peak,
                duration(up_ms),
                left,
                place
            );
        }
    }
    println!();
    println!("HEAVIEST WORKLOADS (ANY AGENT OR TERMINAL, WITH OR WITHOUT PINCH)");
    if workloads.is_empty() {
        println!("  none measured yet");
    } else {
        println!(
            "  {:<28} {:>5} {:>7} {:>5}  WHERE",
            "WORKLOAD", "CPU", "MEM", "PROCS"
        );
        for w in workloads.iter().take(OTHER_ROWS) {
            println!(
                "  {:<28} {:>5} {:>7} {:>5}  {}",
                truncate(&w.name, 28),
                format!("{:.0}%", w.cpu_percent),
                bytes(w.memory_bytes),
                w.process_count,
                workload_place(w)
            );
        }
    }
    println!();
    if !snap.stopped_workloads.is_empty() {
        println!("STOPPED BY THE USER (LAST 24H)");
        for stopped in &snap.stopped_workloads {
            let why = match stopped.strain {
                Some(StrainCause::Memory) => " while memory was running low",
                Some(StrainCause::Cpu) => " while the CPU was maxed out",
                None => "",
            };
            println!(
                "  {} ago: {} ({}, {:.0}% CPU){why}  {}",
                duration(now_ms().saturating_sub(stopped.stopped_at_ms)),
                truncate(&stopped.workload.name, 40),
                bytes(stopped.workload.memory_bytes),
                stopped.workload.cpu_percent,
                workload_place(&stopped.workload)
            );
        }
        println!(
            "  If one of these was yours, the user stopped it on purpose. Don't rerun it \
             unchanged: run less of it, or ask the user."
        );
        println!();
    }
    println!("APPS");
    if others.is_empty() {
        println!("  none measured yet");
    } else {
        println!("  {:<26} {:>5} {:>7}  PROCESSES", "NAME", "CPU", "MEM");
        for app in others.iter().take(OTHER_ROWS) {
            let mut name = app.name.clone();
            if let Some(instance) = &app.instance {
                name.push_str(&format!(" ({})", instance.label()));
            }
            println!(
                "  {:<26} {:>5} {:>7}  {}",
                name,
                format!("{:.0}%", app.cpu_percent),
                bytes(app.memory_bytes),
                app.process_count
            );
        }
    }
    println!();
    let project_name = project
        .as_deref()
        .and_then(|p| p.rsplit('/').next())
        .unwrap_or("this directory");
    println!("LAST RUNS IN {}", project_name.to_uppercase());
    if past.is_empty() {
        println!("  none recorded; jobs started with --job are measured while they run");
    } else {
        println!(
            "  {:<14} {:>8} {:>9} {:>6} {:>7}  FINISHED",
            "NAME", "PEAK CPU", "PEAK MEM", "TOOK", "RESULT"
        );
        for r in past {
            println!(
                "  {:<14} {:>8} {:>9} {:>6} {:>7}  {} ago",
                r.name,
                format!("{:.0}%", r.peak.cpu_percent),
                bytes(r.peak.memory_bytes),
                duration(r.duration_ms),
                format!("exit {}", r.exit_code),
                duration(now_ms().saturating_sub(r.finished_at_ms))
            );
        }
    }
    Ok(())
}

fn strain_line(strain: Strain) -> String {
    let what = match (strain.cause, strain.critical) {
        (StrainCause::Memory, true) => "memory pressure is critical",
        (StrainCause::Memory, false) => "memory pressure is high",
        (StrainCause::Cpu, _) => "the CPU has been maxed out",
    };
    format!(
        "strain: {what} for {}",
        duration(now_ms().saturating_sub(strain.since_ms))
    )
}

/// `pinch@main · Claude Code`.
fn workload_place(w: &Workload) -> String {
    let mut parts: Vec<String> = w.place().into_iter().collect();
    parts.extend(w.started_by.clone());
    if w.process.is_some() {
        parts.push("via pinch".into());
    }
    parts.join(" · ")
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// What the user allows, phrased for the agent reading `pinch load`.
fn waiting_line(settings: Settings) -> &'static str {
    if settings.agents_wait_for_jobs {
        "waiting: allowed. Judge from the numbers below whether your job fits; \
         `pinch wait <id>` if not."
    } else {
        "waiting: off. Start your job when you need it; don't hold it back for other jobs."
    }
}

/// One line of whole-computer usage; CPU is 100% when every core is busy.
fn machine_line(system: &SystemMetrics) -> String {
    if system.memory_total_bytes == 0 {
        return "machine: no reading yet".into();
    }
    let cpu = system
        .cpu_percent
        .map_or("-".into(), |c| format!("{c:.0}%"));
    let mut line = format!(
        "machine: CPU {cpu} · RAM {} available of {} · swap {}",
        bytes(system.memory_available_bytes),
        bytes(system.memory_total_bytes),
        bytes(system.swap_used_bytes)
    );
    if let Some(pressure) = system.memory_pressure {
        line.push_str(match pressure {
            MemoryPressure::Normal => " · memory pressure normal",
            MemoryPressure::Warning => " · memory pressure WARNING",
            MemoryPressure::Critical => " · memory pressure CRITICAL",
        });
    }
    let age = now_ms().saturating_sub(system.sampled_at_ms);
    if age > 10_000 {
        line.push_str(&format!(" (sampled {} ago)", duration(age)));
    }
    line
}

fn logs(name: &str, tail: usize, follow: bool, grep: Option<&str>) -> Result<()> {
    let keep = |line: &str| grep.is_none_or(|g| line.contains(g));
    let Response::Logs { text } = call(Request::Logs {
        name: name.to_string(),
        tail: Some(tail),
    })?
    else {
        bail!("unexpected reply");
    };
    text.lines()
        .filter(|l| keep(l))
        .for_each(|l| println!("{l}"));
    if !follow {
        return Ok(());
    }

    let path = find_process(snapshot()?.processes, name)
        .and_then(|p| p.log_path)
        .context("process has no log file")?;
    let mut file = std::fs::File::open(path)?;
    let mut pos = file.seek(SeekFrom::End(0))?;
    let mut pending = String::new();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let len = file.metadata()?.len();
        if len < pos {
            pos = 0; // truncated
        }
        if len > pos {
            file.seek(SeekFrom::Start(pos))?;
            let mut chunk = String::new();
            file.by_ref().take(len - pos).read_to_string(&mut chunk)?;
            pos = len;
            pending.push_str(&chunk);
            while let Some(i) = pending.find('\n') {
                let line: String = pending.drain(..=i).collect();
                if keep(line.trim_end()) {
                    print!("{line}");
                }
            }
        }
    }
}

fn print_json(value: &impl serde::Serialize) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

fn describe(p: &ProcessInfo) -> String {
    let ports = if p.ports.is_empty() {
        String::new()
    } else {
        format!(
            " :{}",
            p.ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    format!(
        "{}{} (pid {}, up {})",
        p.name,
        ports,
        p.pid.unwrap_or(0),
        duration(now_ms().saturating_sub(p.started_at_ms))
    )
}

fn print_table(processes: &[ProcessInfo]) {
    if processes.is_empty() {
        println!("no processes");
        return;
    }
    println!(
        "{:<18} {:<11} {:<8} {:<8} {:>5} {:>8} {:>7}  WHERE",
        "NAME", "ID", "PORT", "STATUS", "CPU", "MEM", "UP"
    );
    for p in processes {
        let status = match (&p.origin, &p.status) {
            (Origin::Unmanaged, _) if p.recognized => "recognized".to_string(),
            (Origin::Unmanaged, _) => "foreign".to_string(),
            (_, Status::Running) => "running".to_string(),
            (_, Status::Stale) => "stale".to_string(),
            (_, Status::Exited { code: Some(c) }) => format!("exit {c}"),
            (_, Status::Exited { code: None }) => "stopped".to_string(),
        };
        let (cpu, mem) = p
            .metrics
            .map(|m| (format!("{:.0}%", m.cpu_percent), bytes(m.memory_bytes)))
            .unwrap_or_else(|| ("-".into(), "-".into()));
        let port = match p.ports.first() {
            Some(port) => format!(":{port}"),
            None if p.job => "job".into(),
            None => "-".into(),
        };
        let id = if p.origin == Origin::Managed {
            p.id.0.as_str()
        } else {
            "-"
        };
        let repo = p
            .repo
            .as_deref()
            .and_then(|r| r.rsplit('/').next())
            .unwrap_or("");
        let place = match &p.branch {
            Some(b) => format!("{repo}@{b}"),
            None => repo.to_string(),
        };
        let up = if p.status.is_alive() {
            duration(now_ms().saturating_sub(p.started_at_ms))
        } else {
            "-".into()
        };
        println!(
            "{:<18} {:<11} {:<8} {:<8} {:>5} {:>8} {:>7}  {}",
            p.name, id, port, status, cpu, mem, up, place
        );
        if p.origin == Origin::Unmanaged {
            println!(
                "  PID {} · {}",
                p.pid.unwrap_or_default(),
                p.executable.as_deref().unwrap_or("executable unknown")
            );
            println!(
                "  cwd: {}",
                if p.cwd.is_empty() { "unknown" } else { &p.cwd }
            );
            if let Some(app) = &p.launcher_app {
                println!("  via: {app}");
            }
            println!("  command: {}", p.command.join(" "));
        }
    }
}

fn disk_report(refresh: bool) -> Result<DiskReport> {
    match call(Request::Disk { refresh })? {
        Response::Disk { report } => Ok(report),
        other => bail!("unexpected reply: {other:?}"),
    }
}

fn disk(refresh: bool, all: bool, json: bool) -> Result<()> {
    let previous = disk_report(false)?;
    let before = previous.scanned_at_ms;
    let mut report = disk_report(refresh)?;
    if refresh {
        if !json {
            eprintln!(
                "{}",
                if previous.scanning {
                    "Waiting for the scan in progress to finish measuring, then scanning again…"
                } else {
                    "Scanning agent folders…"
                }
            );
        }
        // Verdicts come first; sizes keep filling in afterwards.
        while report.scanned_at_ms == before {
            std::thread::sleep(Duration::from_millis(500));
            report = disk_report(false)?;
        }
    }
    if json {
        print_json(&report);
        return Ok(());
    }
    let Some(scanned) = report.scanned_at_ms else {
        println!("No scan yet. Run with --refresh to scan now.");
        return Ok(());
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let short = |path: &str| match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => path.to_string(),
    };
    let (deletable, kept): (Vec<&Leftover>, Vec<&Leftover>) =
        report.leftovers.iter().partition(|l| l.deletable);
    let total = |items: &[&Leftover]| {
        let known = items.iter().filter_map(|l| l.freeable_bytes).sum::<u64>();
        let unknown = items.iter().any(|l| l.freeable_bytes.is_none());
        format!(
            "{}{}",
            bytes(known),
            if unknown { "+ (measuring)" } else { "" }
        )
    };
    println!(
        "Agent leftovers · scanned {} ago\n",
        duration(now_ms().saturating_sub(scanned))
    );
    let print = |items: &[&Leftover]| {
        for l in items {
            let kind = match l.kind {
                LeftoverKind::Worktree => "worktree",
                LeftoverKind::Folder => "folder",
                LeftoverKind::Container => "container",
            };
            let tool = l.tool.map_or("", AgentTool::label);
            println!(
                "  {:>6}  {:<11} {:<9}  {}",
                l.freeable_bytes.map_or_else(|| "…".into(), bytes),
                tool,
                kind,
                short(&l.path)
            );
            println!("          {}", l.reasons.join(" · "));
        }
    };
    println!(
        "SAFE TO DELETE · {} · {}",
        deletable.len(),
        total(&deletable)
    );
    print(&deletable);
    println!(
        "\nKEPT · {} · {}{}",
        kept.len(),
        total(&kept),
        if all { "" } else { "  (list them with --all)" }
    );
    if all {
        print(&kept);
    } else {
        let mut why = BTreeMap::<String, usize>::new();
        for l in &kept {
            let headline = l.reasons.first().cloned().unwrap_or_default();
            // "3 uncommitted changes" and "1 uncommitted change" read as one.
            let key = headline.trim_start_matches(|c: char| c.is_ascii_digit() || c == ' ');
            *why.entry(key.to_string()).or_default() += 1;
        }
        let mut why: Vec<_> = why.into_iter().collect();
        why.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        for (reason, count) in why {
            println!("  {count:>4}  {reason}");
        }
    }
    for note in &report.notes {
        println!("\nnote: {note}");
    }
    if !deletable.is_empty() {
        let cli = pinch_client::installation::cli_name();
        println!(
            "\nDelete one with `{cli} disk delete <path>`, or all of them with `{cli} disk delete --all`."
        );
    }
    Ok(())
}

fn delete(targets: Vec<String>, all: bool, json: bool) -> Result<()> {
    let report = disk_report(false)?;
    let home = std::env::var("HOME").unwrap_or_default();
    // Accept what `disk` prints: a path (also with `~`), or a container's name.
    let mut ids: Vec<String> = targets
        .into_iter()
        .map(|target| {
            let expanded = match target.strip_prefix('~') {
                Some(rest) => format!("{home}{rest}"),
                None => target.clone(),
            };
            let expanded = expanded.trim_end_matches('/');
            report
                .leftovers
                .iter()
                .find(|l| l.id == expanded || l.path == expanded)
                .map_or(target, |l| l.id.clone())
        })
        .collect();
    if all {
        ids.extend(
            report
                .leftovers
                .into_iter()
                .filter(|l| l.deletable)
                .map(|l| l.id),
        );
    }
    let Response::LeftoversDeleted { results } = call(Request::DeleteLeftovers { ids })? else {
        bail!("unexpected reply");
    };
    if json {
        print_json(&results);
        return Ok(());
    }
    if results.is_empty() {
        println!("Nothing to delete.");
    }
    for r in results {
        match r.result {
            Ok(done) => println!("{done}: {}", r.id),
            Err(why) => println!("kept: {} ({why})", r.id),
        }
    }
    Ok(())
}

fn bytes(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = n as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1}G", mb / 1024.0)
    } else {
        format!("{mb:.0}M")
    }
}

fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h{}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d", secs / 86400),
    }
}
