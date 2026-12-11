//! Workloads: every command running on the Mac, found by watching processes,
//! so the user can see and stop what an agent or a terminal started whether
//! or not it went through Pinch.
//!
//! A shell or an agent puts each command it runs in its own process group,
//! and the group survives the shell exiting, so a group is one workload.
//! A command that detaches helpers into new groups (a test runner starting
//! a web server) keeps them: a group whose leader was started by a process
//! that is not itself a group leader joins that process's workload. Group
//! leaders that start groups are hosts (shells, agents, terminals), and
//! their commands stay separate workloads; so do commands an agent CLI
//! starts, even when the agent is not its group's leader.

use std::collections::{HashMap, HashSet};

use pinch_proto::{Strain, StrainCause, SystemMetrics};

use crate::engine::program_app;

/// What grouping needs from one process.
pub(crate) struct Proc<'a> {
    pub pid: u32,
    pub parent: Option<u32>,
    pub pgid: u32,
    /// Runs as the user running Pinch.
    pub mine: bool,
    pub name: &'a str,
    pub exe: Option<&'a str>,
    /// An agent CLI ([`agent_label`]).
    pub agent: bool,
    pub started_at_s: u64,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

/// One process group of a workload, with `(pid, start time)` of each member,
/// oldest first. The group is the same one while any of them lives in it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Group {
    pub pgid: u32,
    pub members: Vec<(u32, u64)>,
}

/// A workload before it is described for clients.
#[derive(Debug, PartialEq)]
pub(crate) struct Found {
    /// The root group first.
    pub groups: Vec<Group>,
    pub pids: Vec<u32>,
    /// The process that names it: the root group's oldest non-shell process.
    pub representative: u32,
    /// Where to look for the agent or app it ran under.
    pub origin: u32,
    pub started_at_s: u64,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "tcsh", "nu", "login",
];

pub(crate) fn is_shell(name: &str) -> bool {
    SHELLS.contains(&name.trim_start_matches('-'))
}

/// macOS's own daemons: not something a person started.
fn is_system(exe: &str) -> bool {
    [
        "/System/",
        "/usr/libexec/",
        "/usr/sbin/",
        "/sbin/",
        "/Library/Apple/",
    ]
    .iter()
    .any(|prefix| exe.starts_with(prefix))
}

/// Inside an app bundle. Runtimes packaged as bundles inside a framework,
/// like the `Python.app` in `Python3.framework`, are not apps.
fn in_app(exe: Option<&str>) -> bool {
    exe.and_then(program_app)
        .is_some_and(|bundle| !bundle.contains(".framework/"))
}

/// Group processes into workloads. `own_pgid` is Pinch's own group.
pub(crate) fn find(procs: &[Proc<'_>], own_pgid: u32) -> Vec<Found> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut members: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in procs {
        members.entry(p.pgid).or_default().push(p);
    }
    for list in members.values_mut() {
        list.sort_by_key(|p| (p.started_at_s, p.pid));
    }
    // The leader, or the oldest member once the leader has exited.
    let head = |pgid: u32| -> &Proc {
        by_pid
            .get(&pgid)
            .filter(|p| p.pgid == pgid)
            .copied()
            .unwrap_or(members[&pgid][0])
    };
    let is_workload = |pgid: u32| {
        let head = head(pgid);
        pgid > 1
            && pgid != own_pgid
            && members[&pgid].iter().all(|p| p.mine)
            && !in_app(head.exe)
            && head.exe.is_some_and(|exe| !is_system(exe))
    };
    let groups: HashSet<u32> = members
        .keys()
        .copied()
        .filter(|g| is_workload(*g))
        .collect();

    // A group whose leader a non-leader member of another workload started
    // belongs to that workload.
    let joins = |pgid: u32| -> Option<u32> {
        let leader = by_pid.get(&pgid).filter(|p| p.pgid == pgid)?;
        let parent = by_pid.get(&leader.parent?)?;
        (parent.pgid != pgid
            && parent.pid != parent.pgid
            && !parent.agent
            && groups.contains(&parent.pgid))
        .then_some(parent.pgid)
    };
    let root = |mut pgid: u32| {
        for _ in 0..64 {
            match joins(pgid) {
                Some(next) => pgid = next,
                None => break,
            }
        }
        pgid
    };
    let mut workloads: HashMap<u32, Vec<u32>> = HashMap::new();
    for &pgid in &groups {
        workloads.entry(root(pgid)).or_default().push(pgid);
    }

    let mut found: Vec<Found> = workloads
        .into_iter()
        .map(|(root, mut nested)| {
            nested.retain(|g| *g != root);
            nested.sort_unstable();
            let all: Vec<&Proc> = std::iter::once(root)
                .chain(nested.iter().copied())
                .flat_map(|g| members[&g].iter().copied())
                .collect();
            let representative =
                representative(&members[&root], &all).unwrap_or_else(|| head(root));
            Found {
                groups: std::iter::once(root)
                    .chain(nested.iter().copied())
                    .map(|g| Group {
                        pgid: g,
                        members: members[&g]
                            .iter()
                            .map(|p| (p.pid, p.started_at_s))
                            .collect(),
                    })
                    .collect(),
                pids: all.iter().map(|p| p.pid).collect(),
                representative: representative.pid,
                origin: head(root).pid,
                started_at_s: members[&root][0].started_at_s,
                cpu_percent: all.iter().map(|p| p.cpu_percent).sum(),
                memory_bytes: all.iter().map(|p| p.memory_bytes).sum(),
            }
        })
        .collect();
    found.sort_by_key(|w| std::cmp::Reverse(w.memory_bytes));
    found
}

/// The command a group runs: of the processes a shell (or nothing in the
/// group) started, the one heading the most memory. In `cargo build | tail`
/// that is cargo, not tail.
fn representative<'a>(group: &[&'a Proc<'a>], all: &[&'a Proc<'a>]) -> Option<&'a Proc<'a>> {
    let in_group: HashMap<u32, &Proc> = group.iter().map(|p| (p.pid, *p)).collect();
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in all {
        if let Some(parent) = p.parent {
            children.entry(parent).or_default().push(p);
        }
    }
    let subtree_memory = |root: u32| {
        let mut total = 0;
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            for child in children.get(&pid).into_iter().flatten() {
                total += child.memory_bytes;
                stack.push(child.pid);
            }
        }
        total
    };
    group
        .iter()
        .filter(|p| !is_shell(p.name))
        .filter(|p| {
            p.parent
                .and_then(|parent| in_group.get(&parent))
                .is_none_or(|parent| is_shell(parent.name))
        })
        .max_by_key(|p| {
            (
                p.memory_bytes + subtree_memory(p.pid),
                std::cmp::Reverse((p.started_at_s, p.pid)),
            )
        })
        .copied()
}

/// Agent CLIs by executable or script name.
const AGENTS: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("cursor-agent", "Cursor"),
    ("gemini", "Gemini CLI"),
    ("copilot", "Copilot"),
    ("opencode", "OpenCode"),
    ("zeron", "Zeron"),
];

pub(crate) fn agent_label(name: &str, command: &[String]) -> Option<&'static str> {
    let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let mut names = vec![base(name)];
    // Agent CLIs written in JavaScript run as `node /path/to/cli`.
    names.extend(command.iter().take(2).map(|arg| base(arg)));
    AGENTS
        .iter()
        .find(|(cli, _)| names.iter().any(|n| n == cli))
        .map(|(_, label)| *label)
}

/// A short name for a command line: `pnpm test:e2e`, `playwright test`.
pub(crate) fn command_name(command: &[String], fallback: &str) -> String {
    let base = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
    let Some(first) = command.first() else {
        return fallback.to_string();
    };
    let mut words = vec![base(first)];
    let mut rest = &command[1..];
    let program = words[0].to_ascii_lowercase();
    let runtime = matches!(program.as_str(), "node" | "bun" | "deno" | "ruby")
        || program.starts_with("python");
    if runtime && let Some(script) = rest.first().filter(|a| !a.starts_with('-')) {
        words = vec![base(script)];
        rest = &rest[1..];
    }
    words.extend(
        rest.iter()
            .filter(|a| !a.is_empty())
            .take(3)
            .map(|a| if a.contains('/') { base(a) } else { a.clone() }),
    );
    words.join(" ")
}

/// Whether the Mac is struggling. Memory pressure is the kernel's own
/// sustained judgement, so it counts at once; CPU must stay near full for
/// several samples. Calm must also last before the strain ends.
#[derive(Default)]
pub(crate) struct StrainTracker {
    busy: u32,
    calm: u32,
    current: Option<Strain>,
}

const CPU_BUSY_PERCENT: f32 = 85.0;
/// Samples, two seconds apart.
const BUSY_SAMPLES: u32 = 5;
const CALM_SAMPLES: u32 = 5;

impl StrainTracker {
    pub fn update(&mut self, system: &SystemMetrics, now_ms: u64) -> Option<Strain> {
        use pinch_proto::MemoryPressure::{Critical, Warning};
        let pressure = matches!(system.memory_pressure, Some(Warning | Critical));
        let cpu_busy = system.cpu_percent.is_some_and(|c| c >= CPU_BUSY_PERCENT);
        self.busy = if cpu_busy { self.busy + 1 } else { 0 };
        let cpu = if self.current.is_some() {
            cpu_busy
        } else {
            self.busy >= BUSY_SAMPLES
        };
        let cause = if pressure {
            Some(StrainCause::Memory)
        } else if cpu {
            Some(StrainCause::Cpu)
        } else {
            None
        };
        match cause {
            Some(cause) => {
                self.calm = 0;
                self.current = Some(Strain {
                    since_ms: self.current.map_or(now_ms, |s| s.since_ms),
                    cause,
                    critical: system.memory_pressure == Some(Critical),
                });
            }
            None if self.current.is_some() => {
                self.calm += 1;
                if self.calm >= CALM_SAMPLES {
                    self.current = None;
                    self.calm = 0;
                }
            }
            None => {}
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinch_proto::MemoryPressure;

    fn proc<'a>(
        pid: u32,
        parent: u32,
        pgid: u32,
        name: &'a str,
        exe: &'a str,
        mb: u64,
    ) -> Proc<'a> {
        Proc {
            pid,
            parent: Some(parent),
            pgid,
            mine: true,
            name,
            exe: Some(exe),
            agent: name == "claude" || name == "codex",
            started_at_s: 1000 + u64::from(pid),
            cpu_percent: 0.0,
            memory_bytes: mb << 20,
        }
    }

    const ZSH: &str = "/bin/zsh";
    const NODE: &str = "/opt/homebrew/bin/node";
    const PNPM: &str = "/opt/homebrew/bin/pnpm";
    const CLAUDE: &str = "/Users/me/.local/share/claude/versions/2.1.0";
    const T3: &str = "/Applications/T3 Code.app/Contents/MacOS/T3 Code";
    const CHROMIUM: &str = "/Users/me/Library/Caches/ms-playwright/chromium-1200/chrome-mac/Chromium.app/Contents/MacOS/Chromium";

    /// An agent (in an app) runs `pnpm test:e2e` through its shell. Playwright
    /// detaches its web server into a new group and launches a browser.
    fn agent_running_e2e() -> Vec<Proc<'static>> {
        vec![
            proc(10, 1, 10, "T3 Code", T3, 400),
            proc(20, 10, 20, "claude", CLAUDE, 500),
            // The agent's shell leads the command's group.
            proc(30, 20, 30, "zsh", ZSH, 5),
            proc(31, 30, 30, "pnpm", PNPM, 80),
            proc(32, 31, 30, "node", NODE, 900),
            // Detached by the test runner (a non-leader) into its own group.
            proc(40, 32, 40, "node", NODE, 1200),
            proc(41, 40, 40, "node", NODE, 300),
            // The browser is an app bundle; its group is an app, not a workload.
            proc(50, 32, 50, "Chromium", CHROMIUM, 2000),
        ]
    }

    #[test]
    fn a_command_and_the_groups_it_detaches_are_one_workload() {
        let found = find(&agent_running_e2e(), 999);
        let e2e = found.iter().find(|w| w.groups[0].pgid == 30).unwrap();
        let groups: Vec<u32> = e2e.groups.iter().map(|g| g.pgid).collect();
        assert_eq!(groups, vec![30, 40]);
        assert_eq!(e2e.groups[1].members, vec![(40, 1040), (41, 1041)]);
        assert_eq!(e2e.pids.len(), 5);
        assert_eq!(e2e.memory_bytes, (5 + 80 + 900 + 1200 + 300) << 20);
        // Named after pnpm, not the agent's shell.
        assert_eq!(e2e.representative, 31);
    }

    #[test]
    fn hosts_and_apps_do_not_absorb_the_commands_they_start() {
        let found = find(&agent_running_e2e(), 999);
        let roots: Vec<u32> = found.iter().map(|w| w.groups[0].pgid).collect();
        // The agent is its own workload; its command is not part of it.
        let agent = found.iter().find(|w| w.groups[0].pgid == 20).unwrap();
        assert_eq!(agent.pids, vec![20]);
        // T3 Code and the browser are apps.
        assert!(!roots.contains(&10));
        assert!(!roots.contains(&50));
    }

    #[test]
    fn a_command_keeps_its_group_after_its_shell_exits() {
        let mut procs = agent_running_e2e();
        procs.retain(|p| p.pid != 30);
        for p in &mut procs {
            if p.pid == 31 {
                p.parent = Some(1);
            }
        }
        let found = find(&procs, 999);
        let e2e = found.iter().find(|w| w.groups[0].pgid == 30).unwrap();
        assert_eq!(e2e.groups[0].members[0], (31, 1031));
        assert_eq!(e2e.origin, 31);
        // The detached server still joins: its parent is still in the group.
        assert_eq!(e2e.groups.len(), 2);
    }

    #[test]
    fn an_agent_that_does_not_lead_its_group_keeps_its_commands_separate() {
        let procs = vec![
            // A launcher shim leads the group; the agent runs inside it.
            proc(20, 10, 20, "node", NODE, 80),
            proc(21, 20, 20, "codex", "/Users/me/.codex/bin/codex", 300),
            proc(30, 21, 30, "zsh", ZSH, 5),
            proc(31, 30, 30, "cargo", "/Users/me/.cargo/bin/cargo", 900),
        ];
        let found = find(&procs, 999);
        let session = found.iter().find(|w| w.groups[0].pgid == 20).unwrap();
        assert_eq!(session.groups.len(), 1);
        assert!(found.iter().any(|w| w.groups[0].pgid == 30));
    }

    #[test]
    fn a_pipeline_is_named_after_its_heaviest_command() {
        let procs = vec![
            proc(30, 20, 30, "zsh", ZSH, 5),
            proc(32, 30, 30, "tail", "/usr/bin/tail", 1),
            proc(33, 30, 30, "cargo", "/Users/me/.cargo/bin/cargo", 40),
            proc(34, 33, 30, "rustc", "/Users/me/.rustup/rustc", 900),
        ];
        let found = find(&procs, 999);
        assert_eq!(found[0].representative, 33);
    }

    #[test]
    fn terminal_jobs_stay_separate_from_the_login_shell() {
        let terminal = "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal";
        let procs = vec![
            proc(10, 1, 10, "Terminal", terminal, 100),
            proc(11, 10, 11, "login", "/usr/bin/login", 1),
            proc(12, 11, 12, "-zsh", ZSH, 5),
            // Job control gives each job its own group, started by the shell.
            proc(13, 12, 13, "pnpm", PNPM, 50),
            proc(14, 13, 13, "node", NODE, 700),
        ];
        let found = find(&procs, 999);
        let job = found.iter().find(|w| w.groups[0].pgid == 13).unwrap();
        assert_eq!(job.groups.len(), 1);
        let shell = found.iter().find(|w| w.groups[0].pgid == 12).unwrap();
        assert_eq!(shell.pids, vec![12]);
    }

    #[test]
    fn skips_system_other_users_and_pinch_itself() {
        let mut root = proc(60, 1, 60, "node", NODE, 100);
        root.mine = false;
        let procs = vec![
            proc(
                5,
                1,
                5,
                "cloudd",
                "/System/Library/PrivateFrameworks/cloudd",
                100,
            ),
            proc(6, 1, 6, "mdworker", "/usr/libexec/mdworker", 100),
            root,
            proc(70, 1, 70, "pinchd", "/opt/pinch/pinchd", 20),
            proc(
                80,
                1,
                80,
                "python3",
                "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework/Versions/3.9/Resources/Python.app/Contents/MacOS/Python",
                100,
            ),
        ];
        let found = find(&procs, 70);
        let roots: Vec<u32> = found.iter().map(|w| w.groups[0].pgid).collect();
        // A script on the system Python is still somebody's command.
        assert_eq!(roots, vec![80]);
    }

    #[test]
    fn names_commands_by_what_they_run() {
        let cmd = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(
            command_name(&cmd("/opt/homebrew/bin/pnpm test:e2e"), "x"),
            "pnpm test:e2e"
        );
        assert_eq!(
            command_name(
                &cmd("node /repo/node_modules/.bin/playwright test --workers 8 --headed"),
                "x"
            ),
            "playwright test --workers 8"
        );
        assert_eq!(command_name(&[], "cargo"), "cargo");
        // macOS's framework Python runs as `Python`.
        assert_eq!(
            command_name(
                &cmd("/Library/Frameworks/Python3.framework/Python burn.py 6"),
                "x"
            ),
            "burn.py 6"
        );
        assert_eq!(
            agent_label("node", &cmd("node /usr/local/bin/gemini")),
            Some("Gemini CLI")
        );
        assert_eq!(agent_label("claude", &[]), Some("Claude Code"));
        assert_eq!(agent_label("zsh", &cmd("/bin/zsh -c ls")), None);
    }

    fn system(cpu: f32, pressure: Option<MemoryPressure>) -> SystemMetrics {
        SystemMetrics {
            cpu_percent: Some(cpu),
            memory_pressure: pressure,
            ..Default::default()
        }
    }

    #[test]
    fn strain_needs_sustained_cpu_but_memory_pressure_counts_at_once() {
        let mut tracker = StrainTracker::default();
        for i in 0..BUSY_SAMPLES - 1 {
            assert_eq!(tracker.update(&system(95.0, None), i.into()), None);
        }
        let strain = tracker.update(&system(95.0, None), 100).unwrap();
        assert_eq!((strain.cause, strain.since_ms), (StrainCause::Cpu, 100));

        // A dip does not end it; calm has to last.
        assert!(tracker.update(&system(20.0, None), 200).is_some());
        assert_eq!(
            tracker.update(&system(95.0, None), 300).unwrap().since_ms,
            100
        );
        for i in 0..CALM_SAMPLES - 1 {
            assert!(
                tracker
                    .update(&system(20.0, None), 400 + u64::from(i))
                    .is_some()
            );
        }
        assert_eq!(tracker.update(&system(20.0, None), 500), None);

        let strain = tracker
            .update(&system(10.0, Some(MemoryPressure::Critical)), 600)
            .unwrap();
        assert_eq!(strain.cause, StrainCause::Memory);
        assert!(strain.critical);
        let normal = system(10.0, Some(MemoryPressure::Normal));
        assert!(tracker.update(&normal, 700).is_some());
    }
}
