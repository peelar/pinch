//! What coding agents leave on disk: worktrees nobody removed, scratch and
//! temporary folders of finished sessions, and containers whose project
//! folder is gone.
//!
//! A scan runs in the background at low disk priority and its result is
//! cached, so requests never wait on it. Everything is kept unless the
//! evidence says the work is finished and safe: git state, what the owning
//! agent app says about the thread, how long the folder sat untouched, and
//! whether a process still runs in it. Deleting checks all of that again.

mod command;
mod docker;
mod git;
mod size;
mod threads;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Result, bail};
use pinch_client::now_ms;
use pinch_proto::{AgentTool, Deletion, DiskReport, Leftover, LeftoverKind};
use serde::{Deserialize, Serialize};

use threads::{ThreadFact, ThreadState, Threads};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A folder untouched this long, with no thread saying otherwise, is done.
const UNTOUCHED_DAYS: u64 = 7;
const FIRST_SCAN_AFTER: Duration = Duration::from_secs(60);
/// Folders measured at once. Each walk mostly waits on the file system.
const MEASURE_THREADS: usize = 4;
const SCAN_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// Where agents keep their folders. `PINCH_DISK_HOME` points every location
/// at a test directory and turns Docker off, so deleting can be tried
/// without touching real work.
pub struct Roots {
    home: PathBuf,
    /// Claude Code's per-session temporary folders.
    session_temp: PathBuf,
    vibe_kanban: PathBuf,
    trash: PathBuf,
    docker: bool,
    cache: PathBuf,
    /// Removed worktrees whose files are still being deleted.
    deleting: PathBuf,
}

impl Roots {
    pub fn from_env() -> Self {
        let cache = pinch_client::home().join("disk.json");
        let deleting = pinch_client::home().join("deleting");
        if let Some(dir) = std::env::var_os("PINCH_DISK_HOME") {
            let home = PathBuf::from(dir);
            return Self {
                session_temp: home.join("claude-tmp"),
                vibe_kanban: home.join("vibe-kanban/worktrees"),
                trash: home.join(".Trash"),
                docker: false,
                cache,
                deleting,
                home,
            };
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        Self {
            session_temp: PathBuf::from(format!("/private/tmp/claude-{uid}")),
            vibe_kanban: std::env::temp_dir().join("vibe-kanban/worktrees"),
            trash: home.join(".Trash"),
            docker: true,
            cache,
            deleting,
            home,
        }
    }
}

/// How a leftover was found, which decides how it is checked and removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
enum Source {
    Worktree,
    /// A T3 Code chat's folder outside any repository.
    Scratch,
    /// Claude Code's temporary folder for a session in `folder`.
    SessionTemp {
        folder: PathBuf,
    },
    Container,
}

/// Modification times that change when a folder's size is likely to:
/// installs, builds, commits and checkouts.
type Fingerprint = Vec<u64>;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Cache {
    report: DiskReport,
    sources: HashMap<String, Source>,
    /// Walking a checkout full of dependencies takes tens of seconds, so a
    /// size is measured again only when its fingerprint changes.
    #[serde(default)]
    sizes: HashMap<String, (Fingerprint, size::Usage)>,
}

fn mtime_ms(path: &Path) -> u64 {
    path.symlink_metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

fn fingerprint(path: &Path) -> Fingerprint {
    let git_dir = git::worktree_git_dir(path);
    let mut paths = vec![
        path.to_path_buf(),
        path.join("node_modules"),
        path.join("target"),
        path.join(".next"),
    ];
    if let Some(dir) = git_dir {
        paths.push(dir.join("index"));
        paths.push(dir.join("logs/HEAD"));
    }
    paths.iter().map(|p| mtime_ms(p)).collect()
}

pub struct Disk {
    roots: Roots,
    state: Mutex<Cache>,
    /// A scan was asked for while one ran; run another when it finishes.
    rescan: AtomicBool,
    /// Working directories of every process, from the engine's last sample.
    busy: Mutex<Vec<PathBuf>>,
}

impl Disk {
    pub fn new(roots: Roots) -> Arc<Self> {
        let mut cache: Cache = std::fs::read(&roots.cache)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        cache.report.scanning = false;
        Arc::new(Self {
            roots,
            state: Mutex::new(cache),
            rescan: AtomicBool::new(false),
            busy: Mutex::new(Vec::new()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_busy(&self, cwds: Vec<PathBuf>) {
        *self.busy.lock().unwrap_or_else(|e| e.into_inner()) = cwds;
    }

    fn busy_in(&self, folder: &Path) -> bool {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|cwd| cwd.starts_with(folder))
    }

    /// Scan shortly after startup and then every few hours.
    pub fn start(self: &Arc<Self>) {
        // Finish what an earlier engine was still deleting when it quit.
        self.purge(children(&self.roots.deleting));
        let disk = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(FIRST_SCAN_AFTER);
            loop {
                disk.scan_now();
                std::thread::sleep(SCAN_EVERY);
            }
        });
    }

    /// Start a scan in the background unless one is running.
    pub fn refresh(self: &Arc<Self>) {
        let disk = Arc::clone(self);
        std::thread::spawn(move || disk.scan_now());
    }

    fn scan_now(&self) {
        {
            let mut cache = self.lock();
            if cache.report.scanning {
                self.rescan.store(true, Ordering::Relaxed);
                return;
            }
            cache.report.scanning = true;
        }
        loop {
            self.scan_once();
            if !self.rescan.swap(false, Ordering::Relaxed) {
                break;
            }
            self.lock().report.scanning = true;
        }
    }

    fn scan_once(&self) {
        size::throttle_this_thread();
        let (found, notes) = scan(&self.roots);
        let mut pending = Vec::new();
        {
            let mut cache = self.lock();
            let mut found = found;
            // Drop what was deleted while this scan looked around.
            found.retain(|(l, _)| l.kind == LeftoverKind::Container || Path::new(&l.path).exists());
            for (leftover, _) in &mut found {
                if leftover.kind == LeftoverKind::Container || leftover.freeable_bytes.is_some() {
                    continue;
                }
                let print = fingerprint(Path::new(&leftover.path));
                match cache.sizes.get(&leftover.id) {
                    Some((known, usage)) if *known == print => {
                        leftover.freeable_bytes = Some(usage.freeable_bytes);
                    }
                    _ => pending.push((leftover.id.clone(), print)),
                }
            }
            let ids: HashSet<String> = found.iter().map(|(l, _)| l.id.clone()).collect();
            cache.sizes.retain(|id, _| ids.contains(id));
            cache.sources = found
                .iter()
                .map(|(l, source)| (l.id.clone(), source.clone()))
                .collect();
            let mut found: Vec<Leftover> = found.into_iter().map(|(l, _)| l).collect();
            sort(&mut found);
            // Publish the verdicts now; sizes fill in as they are measured.
            cache.report = DiskReport {
                scanned_at_ms: Some(now_ms()),
                scanning: !pending.is_empty(),
                leftovers: found,
                notes,
            };
            self.save(&cache);
        }
        self.measure(pending);
        let mut cache = self.lock();
        cache.report.scanning = false;
        sort(&mut cache.report.leftovers);
        self.save(&cache);
    }

    fn measure(&self, pending: Vec<(String, Fingerprint)>) {
        let queue = Mutex::new(pending);
        std::thread::scope(|scope| {
            for _ in 0..MEASURE_THREADS {
                scope.spawn(|| {
                    size::throttle_this_thread();
                    loop {
                        let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop();
                        let Some((id, print)) = next else { break };
                        let usage = size::measure(Path::new(&id));
                        let mut cache = self.lock();
                        if let Some(leftover) =
                            cache.report.leftovers.iter_mut().find(|l| l.id == id)
                        {
                            leftover.freeable_bytes = Some(usage.freeable_bytes);
                        }
                        cache.sizes.insert(id, (print, usage));
                        // Keep progress if the engine quits mid-scan.
                        if cache.sizes.len().is_multiple_of(10) {
                            self.save(&cache);
                        }
                    }
                });
            }
        });
    }

    fn save(&self, cache: &Cache) {
        if let Ok(bytes) = serde_json::to_vec(cache) {
            let _ = std::fs::write(&self.roots.cache, bytes);
        }
    }

    /// The last scan, with anything a process now runs in held back.
    pub fn report(&self) -> DiskReport {
        let mut report = self.lock().report.clone();
        for leftover in &mut report.leftovers {
            if leftover.kind != LeftoverKind::Container && self.busy_in(Path::new(&leftover.path)) {
                leftover.deletable = false;
                leftover
                    .reasons
                    .insert(0, "A process is running in it".into());
            }
        }
        report
    }

    /// Check each leftover again, from scratch, and remove it only if it is
    /// still safe to. A worktree's files are deleted in the background.
    pub fn delete(self: &Arc<Self>, ids: &[String]) -> Vec<Deletion> {
        let threads = Threads::load(&self.roots.home);
        let mut staged = Vec::new();
        let mut results = Vec::new();
        for id in ids {
            let source = self.lock().sources.get(id).cloned();
            let result = match source {
                None => Err("Not in the last scan; scan again first".to_string()),
                Some(source) => self
                    .delete_one(id, &source, &threads, &mut staged)
                    .map_err(|e| format!("{e:#}")),
            };
            {
                let mut cache = self.lock();
                match &result {
                    Ok(_) => {
                        cache.report.leftovers.retain(|l| &l.id != id);
                        cache.sources.remove(id);
                    }
                    // Show why it stayed until the next scan looks again.
                    Err(why) => {
                        if let Some(l) = cache.report.leftovers.iter_mut().find(|l| &l.id == id) {
                            l.deletable = false;
                            l.reasons = vec![why.clone()];
                        }
                    }
                }
                self.save(&cache);
            }
            results.push(Deletion {
                id: id.clone(),
                result,
            });
        }
        self.purge(staged);
        results
    }

    /// Delete removed worktrees' files in the background, one at a time.
    /// What an exit or an error leaves behind is tried again at startup.
    fn purge(self: &Arc<Self>, staged: Vec<PathBuf>) {
        if staged.is_empty() {
            return;
        }
        let disk = Arc::clone(self);
        std::thread::spawn(move || {
            for folder in staged {
                if let Err(e) = std::fs::remove_dir_all(&folder) {
                    let note = format!("Couldn't finish deleting {}: {e}", folder.display());
                    eprintln!("{note}");
                    disk.lock().report.notes.push(note);
                }
            }
        });
    }

    /// Where to move a worktree so its files can be deleted later.
    fn staging_path(&self) -> Result<PathBuf> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(&self.roots.deleting)?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Ok(self.roots.deleting.join(format!("{}-{n}", now_ms())))
    }

    /// Adds a removed worktree's folder to `staged` when its files remain.
    fn delete_one(
        &self,
        id: &str,
        source: &Source,
        threads: &Threads,
        staged: &mut Vec<PathBuf>,
    ) -> Result<String> {
        let path = PathBuf::from(id);
        if *source != Source::Container && self.busy_in(&path) {
            bail!("A process is running in it");
        }
        match source {
            Source::Worktree => {
                let running = running_container_dirs(&self.roots);
                let leftover = inspect_worktree(&path, &self.roots, threads, &running)?;
                ensure_deletable(&leftover)?;
                let project = leftover.project.as_deref().map(PathBuf::from);
                let Some(project) = project.filter(|p| p.is_dir()) else {
                    bail!("Its repository is gone");
                };
                let folder = self.staging_path()?;
                if git::remove(&project, &path, &folder)? {
                    staged.push(folder);
                }
                Ok(format!(
                    "Removed the worktree; branch {} stays",
                    leftover.branch.as_deref().unwrap_or("(detached)")
                ))
            }
            Source::Scratch => {
                ensure_deletable(&inspect_scratch(&path, threads, true))?;
                trash(&path, &self.roots.trash)
            }
            Source::SessionTemp { folder } => {
                let running = running_container_dirs(&self.roots);
                ensure_deletable(&inspect_session_temp(&path, folder, &running, true))?;
                trash(&path, &self.roots.trash)
            }
            Source::Container => {
                if !self.roots.docker {
                    bail!("Docker is off for this scan");
                }
                let containers = docker::containers(&self.roots.home, false)?.unwrap_or_default();
                let Some(container) = containers.iter().find(|c| c.id == id) else {
                    bail!("The container is gone");
                };
                ensure_deletable(&judge_container(container, &self.roots))?;
                docker::remove(&self.roots.home, &container.id)?;
                Ok("Removed the container; its volumes stay".into())
            }
        }
    }
}

fn ensure_deletable(leftover: &Leftover) -> Result<()> {
    if !leftover.deletable {
        bail!(
            "{}",
            leftover
                .reasons
                .first()
                .map_or("Not safe to remove", String::as_str)
        );
    }
    Ok(())
}

/// Move into the Trash, so the user can still put it back. macOS protects
/// the real Trash, so use its own `trash` command (macOS 14 and later),
/// which also lets Finder's Put Back restore it.
fn trash(path: &Path, trash: &Path) -> Result<String> {
    let system = Path::new("/usr/bin/trash");
    if trash.file_name().is_some_and(|n| n == ".Trash")
        && trash.parent() == std::env::var_os("HOME").as_deref().map(Path::new)
        && system.exists()
    {
        let mut command = std::process::Command::new(system);
        command.arg(path);
        command::stdout(command, Duration::from_secs(10 * 60))
            .map_err(|e| anyhow::anyhow!("Can't move it to the Trash: {e:#}"))?;
        return Ok("Moved to the Trash".into());
    }
    move_into(path, trash)
}

/// Rename into a Trash folder on the same volume, for test homes.
fn move_into(path: &Path, trash: &Path) -> Result<String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "folder".into());
    std::fs::create_dir_all(trash)?;
    let mut target = trash.join(&name);
    if target.exists() {
        target = trash.join(format!("{name} {}", now_ms()));
    }
    std::fs::rename(path, &target)
        .map_err(|e| anyhow::anyhow!("Can't move it to the Trash: {e}"))?;
    Ok("Moved to the Trash".into())
}

// ---- finding leftovers -----------------------------------------------------

/// Folders each agent app creates for its sessions, one level per `*`.
fn agent_roots(roots: &Roots) -> Vec<(AgentTool, PathBuf, usize)> {
    let home = &roots.home;
    vec![
        (AgentTool::T3Code, home.join(".t3/worktrees"), 2),
        (AgentTool::Codex, home.join(".codex/worktrees"), 2),
        (AgentTool::Conductor, home.join("conductor/workspaces"), 2),
        (AgentTool::Cursor, home.join(".cursor/worktrees"), 2),
        (AgentTool::Grok, home.join(".grok/worktrees"), 2),
        (AgentTool::Sculptor, home.join(".sculptor/workspaces"), 1),
        (AgentTool::VibeKanban, roots.vibe_kanban.clone(), 1),
    ]
}

fn tool_of(roots: &Roots, path: &Path) -> Option<AgentTool> {
    if path.starts_with(roots.home.join(".t3")) {
        return Some(AgentTool::T3Code);
    }
    if path.starts_with(&roots.session_temp)
        || path.components().any(|c| c.as_os_str() == ".claude")
    {
        return Some(AgentTool::ClaudeCode);
    }
    agent_roots(roots)
        .into_iter()
        .find(|(_, root, _)| path.starts_with(root))
        .map(|(tool, _, _)| tool)
}

fn children(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
}

fn at_depth(root: &Path, depth: usize) -> Vec<PathBuf> {
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        level = level.iter().flat_map(|d| children(d)).collect();
    }
    level
}

/// Linked worktrees agents created: in each app's folder, and in
/// `.claude/worktrees` of every repository those belong to.
fn find_worktrees(roots: &Roots, threads: &Threads) -> Vec<PathBuf> {
    let mut worktrees: Vec<PathBuf> = agent_roots(roots)
        .into_iter()
        .flat_map(|(tool, root, depth)| {
            let found = at_depth(&root, depth);
            // Sculptor checks out into `<workspace>/code`.
            if tool == AgentTool::Sculptor {
                found.into_iter().map(|w| w.join("code")).collect()
            } else {
                found
            }
        })
        .filter(|path| git::worktree_git_dir(path).is_some())
        .collect();
    let mut projects: HashSet<PathBuf> = worktrees
        .iter()
        .filter_map(|w| pinch_client::project_root(w))
        .collect();
    projects.extend(threads.t3_projects.iter().cloned());
    for project in projects {
        worktrees.extend(
            children(&project.join(".claude/worktrees"))
                .into_iter()
                .filter(|path| git::worktree_git_dir(path).is_some()),
        );
    }
    worktrees.sort();
    worktrees.dedup();
    worktrees
}

fn scan(roots: &Roots) -> (Vec<(Leftover, Source)>, Vec<String>) {
    let threads = Threads::load(&roots.home);
    let mut notes = Vec::new();
    for (tool, source) in [("T3 Code", &threads.t3), ("Codex", &threads.codex)] {
        if let threads::Source::Unreadable(why) = source {
            notes.push(format!("Couldn't read {tool}'s threads: {why}"));
        }
    }
    let containers = if roots.docker {
        match docker::containers(&roots.home, true) {
            Ok(list) => list.unwrap_or_default(),
            Err(e) => {
                notes.push(format!("Couldn't list Docker containers: {e:#}"));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    // Only containers started from an agent's folder are agent leftovers.
    let containers: Vec<_> = containers
        .into_iter()
        .filter(|c| tool_of(roots, &c.working_dir).is_some())
        .collect();
    let running: Vec<PathBuf> = containers
        .iter()
        .filter(|c| c.running)
        .map(|c| c.working_dir.clone())
        .collect();

    let worktrees = find_worktrees(roots, &threads);
    let mut found = Vec::new();
    let queue = Mutex::new(worktrees.iter().collect::<Vec<_>>());
    let results = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..MEASURE_THREADS {
            scope.spawn(|| {
                size::throttle_this_thread();
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop();
                    let Some(worktree) = next else { break };
                    let result = inspect_worktree(worktree, roots, &threads, &running)
                        .map_err(|e| format!("{}: {e:#}", worktree.display()));
                    results
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(result);
                }
            });
        }
    });
    for result in results.into_inner().unwrap_or_else(|e| e.into_inner()) {
        match result {
            Ok(leftover) => found.push((leftover, Source::Worktree)),
            Err(note) => notes.push(note),
        }
    }
    for folder in children(&roots.home.join(".t3/scratch")) {
        found.push((inspect_scratch(&folder, &threads, false), Source::Scratch));
    }

    for container in containers.iter().filter(|c| !c.working_dir.exists()) {
        found.push((judge_container(container, roots), Source::Container));
    }

    // Claude Code names each temporary folder after the session's folder,
    // with every character other than a letter or digit replaced by `-`.
    // That cannot be decoded, so match it against folders we know of.
    // Different paths can encode to the same name (`a/b` and `a.b`), so a
    // folder counts as gone only when every path it could be is gone.
    let mut known: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for path in worktrees
        .into_iter()
        .chain(threads.paths().map(Path::to_path_buf))
        .chain(children(&roots.home.join(".t3/scratch")))
    {
        known.entry(encode(&path)).or_default().push(path);
    }
    for temp in children(&roots.session_temp) {
        let name = temp.file_name().unwrap_or_default().to_string_lossy();
        let Some(candidates) = known.get(name.as_ref()) else {
            continue;
        };
        if candidates.iter().any(|p| p.exists()) {
            continue;
        }
        let folder = &candidates[0];
        found.push((
            inspect_session_temp(&temp, folder, &running, false),
            Source::SessionTemp {
                folder: folder.clone(),
            },
        ));
    }
    // Worktrees finish in any order; keep the report stable between scans.
    found.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
    (found, notes)
}

/// Deletable first, then the biggest.
fn sort(leftovers: &mut [Leftover]) {
    leftovers.sort_by(|a, b| {
        b.deletable
            .cmp(&a.deletable)
            .then(b.freeable_bytes.cmp(&a.freeable_bytes))
    });
}

fn encode(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn running_container_dirs(roots: &Roots) -> Vec<PathBuf> {
    if !roots.docker {
        return Vec::new();
    }
    docker::containers(&roots.home, false)
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.running)
        .map(|c| c.working_dir)
        .collect()
}

// ---- judging ---------------------------------------------------------------

fn idle_days(newest_ms: Option<u64>) -> Option<u64> {
    newest_ms.map(|ms| now_ms().saturating_sub(ms) / DAY_MS)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn thread_keeps(fact: &ThreadFact, tool: Option<AgentTool>) -> Option<String> {
    let app = tool.map_or("its app", AgentTool::label);
    match fact {
        ThreadFact::State(ThreadState::Open) => Some("Its thread is still open".into()),
        ThreadFact::State(ThreadState::Pinned) => Some("Its thread is pinned".into()),
        ThreadFact::Unknown(_) => Some(format!("Couldn't read {app}'s threads")),
        _ => None,
    }
}

fn thread_finished(fact: &ThreadFact) -> Option<String> {
    match fact {
        ThreadFact::State(ThreadState::Settled) => Some("Its thread is settled".into()),
        ThreadFact::State(ThreadState::Archived) => Some("Its thread is archived".into()),
        ThreadFact::State(ThreadState::Deleted) => Some("Its thread was deleted".into()),
        _ => None,
    }
}

struct WorktreeFacts {
    git: git::Facts,
    thread: ThreadFact,
    idle_days: Option<u64>,
    container_running: bool,
}

/// Keep reasons come first; with none, the worktree goes once its thread
/// is finished, or, when no thread says so, after a week untouched.
fn judge_worktree(f: &WorktreeFacts, tool: Option<AgentTool>) -> (bool, Vec<String>) {
    let g = &f.git;
    let mut keep = Vec::new();
    if !g.registered {
        keep.push("Git no longer tracks this worktree, so its work can't be checked".into());
    } else {
        if g.locked {
            keep.push("Git has it locked; an agent may be using it".into());
        }
        if g.changes > 0 {
            keep.push(plural(
                g.changes,
                "uncommitted change",
                "uncommitted changes",
            ));
        }
        if g.detached_unsaved {
            keep.push("Has commits that no branch contains".into());
        }
        if !g.unrebuildable_ignored.is_empty() {
            let shown: Vec<&str> = g
                .unrebuildable_ignored
                .iter()
                .take(3)
                .map(String::as_str)
                .collect();
            keep.push(format!(
                "Ignored files may be the only copy: {}",
                shown.join(", ")
            ));
        }
    }
    keep.extend(thread_keeps(&f.thread, tool));
    if f.container_running {
        keep.push("A running container uses it".into());
    }
    if f.idle_days == Some(0) {
        keep.push("Used in the last day".into());
    }
    if !keep.is_empty() {
        return (false, keep);
    }

    let mut done = Vec::new();
    if let Some(reason) = thread_finished(&f.thread) {
        done.push(reason);
    } else if let Some(days) = f.idle_days.filter(|d| *d >= UNTOUCHED_DAYS) {
        done.push(format!("Untouched for {days} days"));
    }
    if done.is_empty() {
        let days = f.idle_days.unwrap_or(0);
        return (
            false,
            vec![format!(
                "Used {} ago; waiting for {UNTOUCHED_DAYS} days untouched",
                plural(days as usize, "day", "days")
            )],
        );
    }
    let branch = g.branch.as_deref().unwrap_or("(detached)");
    done.push(if g.local_commits == 0 {
        "Every commit is on a remote".into()
    } else if g.merged {
        format!("Branch {branch} is merged")
    } else {
        format!(
            "Branch {branch} keeps its {}",
            plural(g.local_commits, "local commit", "local commits")
        )
    });
    (true, done)
}

fn inspect_worktree(
    path: &Path,
    roots: &Roots,
    threads: &Threads,
    running_containers: &[PathBuf],
) -> Result<Leftover> {
    let tool = tool_of(roots, path);
    let git = git::inspect(path)?;
    // `docker compose up -d` leaves no process inside the folder, so look
    // for running containers started from it or from its session's
    // temporary folder.
    let session_temp = roots.session_temp.join(encode(path));
    let container_running = running_containers
        .iter()
        .any(|dir| dir.starts_with(path) || dir.starts_with(&session_temp));
    // Edits to tracked files show up as uncommitted changes, so commits,
    // checkouts, staging and the folder itself say when it was last used.
    let newest = git
        .git_activity_ms
        .max(Some(mtime_ms(path)).filter(|ms| *ms > 0));
    let mut facts = WorktreeFacts {
        thread: threads.fact(tool, path),
        idle_days: idle_days(newest),
        container_running,
        git,
    };
    let (mut deletable, mut reasons) = judge_worktree(&facts, tool);
    if deletable {
        facts.git.unrebuildable_ignored = git::unrebuildable_ignored(path)?;
        (deletable, reasons) = judge_worktree(&facts, tool);
    }
    Ok(Leftover {
        id: path.to_string_lossy().into_owned(),
        kind: LeftoverKind::Worktree,
        tool,
        path: path.to_string_lossy().into_owned(),
        project: facts
            .git
            .project
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        branch: facts.git.branch.clone(),
        freeable_bytes: None,
        modified_ms: newest,
        deletable,
        reasons,
    })
}

/// A chat's scratch folder may hold what the user asked for, so it goes
/// only after the chat itself is archived or deleted and a week has passed.
fn judge_scratch(thread: &ThreadFact, idle_days: Option<u64>) -> (bool, Vec<String>) {
    if let Some(reason) = thread_keeps(thread, Some(AgentTool::T3Code)) {
        return (false, vec![reason]);
    }
    let finished = match thread {
        ThreadFact::State(ThreadState::Archived) => "Its chat is archived",
        ThreadFact::State(ThreadState::Deleted) => "Its chat was deleted",
        _ => {
            return (
                false,
                vec!["Its chat is not archived; the files may be yours".into()],
            );
        }
    };
    match idle_days {
        Some(days) if days >= UNTOUCHED_DAYS => (
            true,
            vec![finished.into(), format!("Untouched for {days} days")],
        ),
        _ => (
            false,
            vec![format!(
                "{finished}, but it was used in the last {UNTOUCHED_DAYS} days"
            )],
        ),
    }
}

/// The folder and what sits directly in it. Walking all of it is left to
/// the size measurement.
fn shallow_newest_ms(path: &Path) -> Option<u64> {
    std::iter::once(path.to_path_buf())
        .chain(
            std::fs::read_dir(path)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path()),
        )
        .map(|p| mtime_ms(&p))
        .max()
        .filter(|ms| *ms > 0)
}

/// Scans look one level deep; deleting walks the whole folder, so a
/// recent write anywhere inside keeps it.
fn newest_ms(path: &Path, deep: bool) -> Option<u64> {
    if deep {
        size::measure(path).newest_ms
    } else {
        shallow_newest_ms(path)
    }
}

fn inspect_scratch(path: &Path, threads: &Threads, deep: bool) -> Leftover {
    let newest = newest_ms(path, deep);
    let (deletable, reasons) = judge_scratch(
        &threads.fact(Some(AgentTool::T3Code), path),
        idle_days(newest),
    );
    Leftover {
        id: path.to_string_lossy().into_owned(),
        kind: LeftoverKind::Folder,
        tool: Some(AgentTool::T3Code),
        path: path.to_string_lossy().into_owned(),
        project: None,
        branch: None,
        freeable_bytes: None,
        modified_ms: newest,
        deletable,
        reasons,
    }
}

fn inspect_session_temp(path: &Path, folder: &Path, running: &[PathBuf], deep: bool) -> Leftover {
    let newest = newest_ms(path, deep);
    let mut reasons = vec![
        "Session folder is gone".to_string(),
        format!("Session folder: {}", folder.display()),
    ];
    let mut keep = Vec::new();
    if running.iter().any(|dir| dir.starts_with(path)) {
        keep.push("A running container uses it".to_string());
    }
    if folder.exists() {
        keep.push("Its session's folder exists again".to_string());
    }
    if idle_days(newest).is_none_or(|d| d < 1) {
        keep.push("Used in the last day".to_string());
    }
    let deletable = keep.is_empty();
    if !deletable {
        reasons = keep;
    }
    Leftover {
        id: path.to_string_lossy().into_owned(),
        kind: LeftoverKind::Folder,
        tool: Some(AgentTool::ClaudeCode),
        path: path.to_string_lossy().into_owned(),
        project: Some(folder.to_string_lossy().into_owned()),
        branch: None,
        freeable_bytes: None,
        modified_ms: newest,
        deletable,
        reasons,
    }
}

fn judge_container(container: &docker::Container, roots: &Roots) -> Leftover {
    let gone = !container.working_dir.exists();
    let (deletable, reasons) = if container.running {
        (false, vec!["Still running".to_string()])
    } else if !gone {
        (false, vec!["Its folder exists again".to_string()])
    } else {
        (
            true,
            vec![
                "Stopped; folder is gone".to_string(),
                format!("Started from {}", container.working_dir.display()),
            ],
        )
    };
    Leftover {
        id: container.id.clone(),
        kind: LeftoverKind::Container,
        tool: tool_of(roots, &container.working_dir),
        path: container.name.clone(),
        project: Some(container.working_dir.to_string_lossy().into_owned()),
        branch: None,
        freeable_bytes: Some(container.writable_bytes),
        modified_ms: None,
        deletable,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> git::Facts {
        git::Facts {
            registered: true,
            branch: Some("feature".into()),
            ..git::Facts::default()
        }
    }

    fn facts(git: git::Facts, thread: ThreadFact, idle: u64) -> WorktreeFacts {
        WorktreeFacts {
            git,
            thread,
            idle_days: Some(idle),
            container_running: false,
        }
    }

    const T3: Option<AgentTool> = Some(AgentTool::T3Code);

    #[test]
    fn finished_threads_free_clean_worktrees() {
        let settled = ThreadFact::State(ThreadState::Settled);
        let (ok, reasons) = judge_worktree(&facts(clean(), settled.clone(), 2), T3);
        assert!(ok);
        assert_eq!(reasons[0], "Its thread is settled");
        assert_eq!(reasons[1], "Every commit is on a remote");

        let mut local = clean();
        local.local_commits = 2;
        let (ok, reasons) = judge_worktree(&facts(local, settled, 2), T3);
        assert!(ok, "the branch keeps local commits after removal");
        assert_eq!(reasons[1], "Branch feature keeps its 2 local commits");
    }

    #[test]
    fn anything_that_could_be_lost_keeps_the_worktree() {
        let deleted = ThreadFact::State(ThreadState::Deleted);
        let cases: Vec<(git::Facts, &str)> = vec![
            (
                git::Facts {
                    changes: 3,
                    ..clean()
                },
                "3 uncommitted changes",
            ),
            (
                git::Facts {
                    detached_unsaved: true,
                    ..clean()
                },
                "Has commits that no branch contains",
            ),
            (
                git::Facts {
                    unrebuildable_ignored: vec![".env.local".into()],
                    ..clean()
                },
                "Ignored files may be the only copy: .env.local",
            ),
            (
                git::Facts {
                    locked: true,
                    ..clean()
                },
                "Git has it locked; an agent may be using it",
            ),
            (
                git::Facts::default(),
                "Git no longer tracks this worktree, so its work can't be checked",
            ),
        ];
        for (git, reason) in cases {
            let (ok, reasons) = judge_worktree(&facts(git, deleted.clone(), 30), T3);
            assert!(!ok, "{reason}");
            assert_eq!(reasons[0], reason);
        }
    }

    #[test]
    fn open_or_unreadable_threads_and_recent_use_keep_it() {
        for (thread, idle, reason) in [
            (
                ThreadFact::State(ThreadState::Open),
                30,
                "Its thread is still open",
            ),
            (
                ThreadFact::Unknown("no such table".into()),
                30,
                "Couldn't read T3 Code's threads",
            ),
            (
                ThreadFact::State(ThreadState::Deleted),
                0,
                "Used in the last day",
            ),
            (
                ThreadFact::None,
                3,
                "Used 3 days ago; waiting for 7 days untouched",
            ),
        ] {
            let (ok, reasons) = judge_worktree(&facts(clean(), thread, idle), T3);
            assert!(!ok);
            assert_eq!(reasons[0], reason);
        }
        let (ok, reasons) = judge_worktree(&facts(clean(), ThreadFact::None, 9), T3);
        assert!(ok);
        assert_eq!(reasons[0], "Untouched for 9 days");
    }

    #[test]
    fn a_running_container_keeps_its_worktree() {
        let mut f = facts(clean(), ThreadFact::State(ThreadState::Deleted), 30);
        f.container_running = true;
        let (ok, reasons) = judge_worktree(&f, T3);
        assert!(!ok);
        assert_eq!(reasons[0], "A running container uses it");
    }

    #[test]
    fn scratch_folders_wait_for_an_archived_chat_and_a_quiet_week() {
        let settled = ThreadFact::State(ThreadState::Settled);
        assert!(!judge_scratch(&settled, Some(30)).0);
        let deleted = ThreadFact::State(ThreadState::Deleted);
        assert!(!judge_scratch(&deleted, Some(2)).0);
        assert!(judge_scratch(&deleted, Some(8)).0);
        assert!(!judge_scratch(&ThreadFact::Unknown("x".into()), Some(30)).0);
    }

    fn run(dir: &Path, program: &str, args: &[&str]) {
        let out = std::process::Command::new(program)
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            // Reflog entries carry this time, so the worktrees look idle.
            .env("GIT_AUTHOR_DATE", "2026-01-01T10:00:00")
            .env("GIT_COMMITTER_DATE", "2026-01-01T10:00:00")
            .output()
            .unwrap();
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
    }

    fn age(path: &Path) {
        let old = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60);
        std::fs::File::open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
    }

    #[test]
    fn delete_checks_again_and_removes_only_what_is_still_safe() {
        let root = std::env::temp_dir().join(format!("pinch-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let main = home.join("Code/app");
        std::fs::create_dir_all(&main).unwrap();
        let git = "/usr/bin/git";
        run(&root, git, &["init", "-q", "--bare", "remote.git"]);
        run(&main, git, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join("README.md"), "hi").unwrap();
        run(&main, git, &["add", "."]);
        run(&main, git, &["commit", "-q", "-m", "init"]);
        let remote = root.join("remote.git");
        run(
            &main,
            git,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run(&main, git, &["push", "-q", "origin", "main"]);
        let worktrees = home.join(".t3/worktrees/app");
        for name in ["clean", "dirty", "race"] {
            let path = worktrees.join(name);
            run(
                &main,
                git,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    name,
                    path.to_str().unwrap(),
                    "main",
                ],
            );
        }
        std::fs::write(worktrees.join("dirty/README.md"), "edited").unwrap();
        let scratch = home.join(".t3/scratch/old-chat");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("report.md"), "report").unwrap();

        let db = home.join(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let settled = r#""settledAt":"2026-01-02T10:00:00.000Z""#;
        let mut sql = String::from(
            "create table orchestration_v2_projection_threads (deleted_at text, payload_json text);\
             create table projection_projects (workspace_root text, deleted_at text);",
        );
        for name in ["clean", "dirty", "race"] {
            let path = worktrees.join(name);
            sql += &format!(
                "insert into orchestration_v2_projection_threads values (null, '{{\"worktreePath\":\"{}\",{settled}}}');",
                path.display()
            );
        }
        sql += &format!(
            "insert into orchestration_v2_projection_threads values (null, '{{\"worktreePath\":\"{}\",\"deletedAt\":\"2026-01-03T10:00:00.000Z\"}}');",
            scratch.display()
        );
        run(&root, "/usr/bin/sqlite3", &[db.to_str().unwrap(), &sql]);

        for name in ["clean", "dirty", "race"] {
            let path = worktrees.join(name);
            let git_dir = git::worktree_git_dir(&path).unwrap();
            for p in [path.clone(), git_dir.join("HEAD"), git_dir.join("index")] {
                age(&p);
            }
        }
        age(&scratch.join("report.md"));
        age(&scratch);

        let disk = Disk::new(Roots {
            home: home.clone(),
            session_temp: root.join("claude-tmp"),
            vibe_kanban: root.join("vibe-kanban"),
            trash: root.join("Trash"),
            docker: false,
            cache: root.join("disk.json"),
            deleting: root.join("deleting"),
        });
        disk.scan_now();
        let report = disk.report();
        let verdict = |path: &Path| {
            report
                .leftovers
                .iter()
                .find(|l| Path::new(&l.path) == path)
                .map(|l| l.deletable)
        };
        assert_eq!(verdict(&worktrees.join("clean")), Some(true));
        assert_eq!(verdict(&worktrees.join("race")), Some(true));
        assert_eq!(verdict(&worktrees.join("dirty")), Some(false));
        assert_eq!(verdict(&scratch), Some(true));
        assert!(report.leftovers.iter().all(|l| l.freeable_bytes.is_some()));

        // Work lands in `race` after the scan.
        std::fs::write(worktrees.join("race/notes.txt"), "new work").unwrap();
        let ids: Vec<String> = [
            worktrees.join("clean"),
            worktrees.join("race"),
            scratch.clone(),
        ]
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
        let results = disk.delete(&ids);
        assert!(results[0].result.is_ok(), "{:?}", results[0]);
        assert!(!worktrees.join("clean").exists());
        assert_eq!(
            results[1].result.as_ref().unwrap_err(),
            "1 uncommitted change"
        );
        assert!(worktrees.join("race/notes.txt").exists());
        assert!(results[2].result.is_ok(), "{:?}", results[2]);
        assert!(root.join("Trash/old-chat/report.md").exists());
        assert!(worktrees.join("dirty").exists());
        // The branch of the removed worktree stays.
        run(
            &main,
            git,
            &["rev-parse", "--verify", "-q", "refs/heads/clean"],
        );
        let race = disk.report();
        let race = race
            .leftovers
            .iter()
            .find(|l| l.path.ends_with("/race"))
            .unwrap();
        assert!(!race.deletable, "a refusal shows until the next scan");

        // Files of removed worktrees go in the background, and a new engine
        // finishes what the last one left.
        let deleting = root.join("deleting");
        let emptied = || {
            for _ in 0..200 {
                if children(&deleting).is_empty() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            false
        };
        assert!(emptied());
        std::fs::create_dir_all(deleting.join("interrupted/node_modules")).unwrap();
        disk.start();
        assert!(emptied());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn session_folders_encode_like_claude_code() {
        assert_eq!(
            encode(Path::new("/Users/me/.t3/worktrees/pinch/t3-1a")),
            "-Users-me--t3-worktrees-pinch-t3-1a"
        );
    }
}
