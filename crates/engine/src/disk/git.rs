//! The state of a linked git worktree, read without changing anything:
//! `--no-optional-locks` keeps `git status` from rewriting the index.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::command;

/// Ignored entries that tools recreate on their own. Anything else that git
/// ignores, such as `.env.local` or a local database, may be the only copy,
/// and `git worktree remove` would delete it without asking.
const REBUILDABLE: &[&str] = &[
    "node_modules",
    ".pnpm-store",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".output",
    ".svelte-kit",
    ".astro",
    ".turbo",
    ".vercel",
    ".cache",
    ".parcel-cache",
    ".eslintcache",
    ".angular",
    ".expo",
    ".gradle",
    ".dart_tool",
    "coverage",
    "storybook-static",
    "playwright-report",
    "test-results",
    "blob-report",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    ".venv",
    "venv",
    "DerivedData",
    "Pods",
    ".build",
    ".zig-cache",
    "zig-out",
    ".DS_Store",
    "next-env.d.ts",
    ".contentlayer",
    ".docusaurus",
    ".wrangler",
    ".react-router",
    ".vite",
    ".terraform",
];

fn rebuildable(entry: &str) -> bool {
    let entry = entry.trim_end_matches('/');
    let name = entry.rsplit('/').next().unwrap_or(entry);
    REBUILDABLE.contains(&name)
        // Husky writes its hook scripts into `.husky/_` on install.
        || entry == ".husky/_"
        || entry.ends_with("/.husky/_")
        || name.ends_with(".tsbuildinfo")
        || name.ends_with(".log")
        || name.ends_with(".pyc")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Its repository still lists it. When not, its work cannot be checked.
    pub registered: bool,
    pub project: Option<PathBuf>,
    pub branch: Option<String>,
    /// Modified, staged, or untracked files.
    pub changes: usize,
    /// HEAD is detached at commits no branch, tag, or remote contains.
    pub detached_unsaved: bool,
    /// Commits on the branch that no remote has.
    pub local_commits: usize,
    /// Merging the branch into the default branch would change nothing, as
    /// after a squash merge.
    pub merged: bool,
    pub unrebuildable_ignored: Vec<String>,
    pub git_activity_ms: Option<u64>,
    /// Git took a lock on it, as Claude Code does while an agent works there.
    pub locked: bool,
}

fn git(dir: &Path) -> Command {
    let mut git = Command::new("/usr/bin/git");
    git.arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    git
}

fn output(command: Command) -> Result<String> {
    command::stdout(command, Duration::from_secs(60))
}

/// The private git directory of a linked worktree, from its `.git` file.
/// `None` for a main checkout or a folder that is not a checkout.
pub fn worktree_git_dir(worktree: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(worktree.join(".git")).ok()?;
    let dir = text.trim().strip_prefix("gitdir:")?.trim();
    Some(worktree.join(dir))
}

fn mtime_ms(path: &Path) -> Option<u64> {
    let modified = path.metadata().ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as u64,
    )
}

/// `<old> <new> <name> <<email>> <seconds> <zone>\t<message>`
fn last_reflog_ms(log: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(log).ok()?;
    let entry = text.lines().rev().find(|l| !l.trim().is_empty())?;
    let (who, _) = entry.split_once('\t').unwrap_or((entry, ""));
    let mut fields = who.rsplitn(3, ' ');
    let _zone = fields.next()?;
    let seconds: u64 = fields.next()?.parse().ok()?;
    Some(seconds * 1000)
}

pub fn inspect(worktree: &Path) -> Result<Facts> {
    let Some(git_dir) = worktree_git_dir(worktree) else {
        bail!("not a linked git worktree");
    };
    let mut facts = Facts {
        registered: git_dir.is_dir(),
        project: pinch_client::project_root(worktree),
        ..Facts::default()
    };
    if !facts.registered {
        return Ok(facts);
    }
    facts.locked = git_dir.join("locked").exists();
    // `git gc` rewrites every worktree's reflog, so the reflog's own time
    // is when its last entry says, not when the file changed.
    facts.git_activity_ms = [git_dir.join("HEAD"), git_dir.join("index")]
        .iter()
        .filter_map(|p| mtime_ms(p))
        .chain(last_reflog_ms(&git_dir.join("logs/HEAD")))
        .max();

    let mut status = git(worktree);
    status.args(["status", "--porcelain=v1", "-z", "--untracked-files=normal"]);
    facts.changes = output(status)?.split('\0').filter(|e| e.len() > 3).count();

    let mut branch = git(worktree);
    branch.args(["symbolic-ref", "-q", "--short", "HEAD"]);
    facts.branch = output(branch)
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty());

    if facts.branch.is_none() {
        let mut containing = git(worktree);
        containing.args([
            "for-each-ref",
            "--count=1",
            "--contains",
            "HEAD",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ]);
        facts.detached_unsaved = output(containing)?.trim().is_empty();
    }

    let mut local = git(worktree);
    local.args(["rev-list", "--count", "HEAD", "--not", "--remotes"]);
    facts.local_commits = output(local)?.trim().parse().context("rev-list count")?;
    if facts.local_commits > 0 {
        facts.merged = merged_into_default(worktree).unwrap_or(false);
    }
    Ok(facts)
}

/// Ignored files that tools do not recreate. Listing ignored files walks
/// the whole checkout, so callers ask only when nothing else keeps it.
pub fn unrebuildable_ignored(worktree: &Path) -> Result<Vec<String>> {
    let mut status = git(worktree);
    status.args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
        "--ignored=traditional",
    ]);
    Ok(output(status)?
        .split('\0')
        .filter_map(|e| e.strip_prefix("!! "))
        .filter(|path| !rebuildable(path))
        .map(str::to_string)
        .collect())
}

/// Whether the default branch already has everything HEAD changes: merging
/// HEAD in would leave its tree as it is. This also recognizes squash and
/// rebase merges, whose commits differ from the branch's.
fn merged_into_default(worktree: &Path) -> Result<bool> {
    let default = [
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
    ]
    .into_iter()
    .find(|r| {
        let mut verify = git(worktree);
        verify.args(["rev-parse", "--verify", "-q", r]);
        output(verify).is_ok()
    })
    .context("no default branch")?;
    let mut tree = git(worktree);
    tree.args(["rev-parse", &format!("{default}^{{tree}}")]);
    let default_tree = output(tree)?;
    let mut merge = git(worktree);
    merge.args([
        "merge-tree",
        "--write-tree",
        "--no-messages",
        default,
        "HEAD",
    ]);
    let merged = output(merge)?;
    Ok(merged.lines().next() == Some(default_tree.trim()))
}

/// Remove a worktree; its branch stays. Unlinking a checkout full of
/// dependencies takes seconds to minutes, so move it to `staged`, let git
/// forget it, and return true: the caller then deletes `staged`.
///
/// Git skips its own checks for a folder that is already gone, apart from
/// the lock, so make them here. Where the move can't work, git removes the
/// folder itself and this returns false.
pub fn remove(project: &Path, worktree: &Path, staged: &Path) -> Result<bool> {
    let mut forget = git(project);
    forget.arg("worktree").arg("remove").arg(worktree);
    // Stopping git halfway would leave a half-deleted checkout, so give a
    // checkout with hundreds of thousands of files all the time it needs.
    let forget = || command::stdout(forget, Duration::from_secs(60 * 60));

    // Git refuses submodules, whose commits may exist nowhere else.
    if has_submodules(worktree)? {
        return forget().map(|_| false);
    }
    let mut status = git(worktree);
    status.args(["status", "--porcelain=v1", "--untracked-files=normal"]);
    if !output(status)?.is_empty() {
        bail!("It has uncommitted changes");
    }
    // Fails when `staged` is on another volume.
    if std::fs::rename(worktree, staged).is_err() {
        return forget().map(|_| false);
    }
    if let Err(why) = forget() {
        std::fs::rename(staged, worktree)
            .with_context(|| format!("{why:#}; it is now at {}", staged.display()))?;
        return Err(why);
    }
    Ok(true)
}

fn has_submodules(worktree: &Path) -> Result<bool> {
    if worktree_git_dir(worktree).is_some_and(|dir| dir.join("modules").is_dir()) {
        return Ok(true);
    }
    let mut files = git(worktree);
    files.args(["ls-files", "--stage", "-z"]);
    // Mode 160000 marks a commit of another repository.
    Ok(output(files)?
        .split('\0')
        .any(|entry| entry.starts_with("160000 ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflog_time_comes_from_its_last_entry() {
        let dir = std::env::temp_dir().join(format!("pinch-reflog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("HEAD");
        std::fs::write(
            &log,
            "0000 1111 A B <a@b> 1700000000 +0100\tclone\n1111 2222 A B <a@b> 1761650000 +0100\tcommit: x y\n",
        )
        .unwrap();
        assert_eq!(last_reflog_ms(&log), Some(1_761_650_000_000));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_tool_output_counts_as_rebuildable() {
        assert!(rebuildable("node_modules/"));
        assert!(rebuildable("apps/web/.next/"));
        assert!(rebuildable("packages/a/tsconfig.tsbuildinfo"));
        assert!(rebuildable(".husky/_/"));
        assert!(!rebuildable(".husky/pre-commit"));
        assert!(!rebuildable(".env.local"));
        assert!(!rebuildable("data/dev.sqlite"));
    }

    fn sh(dir: &Path, args: &[&str]) {
        let status = Command::new("/usr/bin/git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    #[test]
    fn reads_changes_local_commits_and_detached_heads() {
        let root = std::env::temp_dir().join(format!("pinch-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main = root.join("main");
        std::fs::create_dir_all(&main).unwrap();
        sh(&main, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join(".gitignore"), "node_modules/\n.env.local\n").unwrap();
        sh(&main, &["add", "."]);
        sh(&main, &["commit", "-q", "-m", "init"]);
        let wt = root.join("wt");
        sh(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt.to_str().unwrap(),
            ],
        );

        let clean = inspect(&wt).unwrap();
        assert!(clean.registered);
        assert_eq!(clean.branch.as_deref(), Some("feature"));
        assert_eq!(clean.changes, 0);
        // No remote at all: the initial commit is local.
        assert_eq!(clean.local_commits, 1);
        assert_eq!(
            clean.project.as_deref().map(|p| p.canonicalize().unwrap()),
            Some(main.canonicalize().unwrap())
        );

        std::fs::create_dir_all(wt.join("node_modules/x")).unwrap();
        std::fs::write(wt.join(".env.local"), "SECRET=1").unwrap();
        std::fs::write(wt.join("new.txt"), "work").unwrap();
        let dirty = inspect(&wt).unwrap();
        assert_eq!(dirty.changes, 1);
        assert_eq!(
            unrebuildable_ignored(&wt).unwrap(),
            vec![".env.local".to_string()]
        );

        std::fs::remove_file(wt.join("new.txt")).unwrap();
        std::fs::remove_file(wt.join(".env.local")).unwrap();
        sh(&wt, &["checkout", "-q", "--detach"]);
        sh(&wt, &["commit", "-q", "--allow-empty", "-m", "lost"]);
        assert!(inspect(&wt).unwrap().detached_unsaved);

        std::fs::remove_dir_all(main.join(".git/worktrees")).unwrap();
        assert!(!inspect(&wt).unwrap().registered);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn removing_keeps_what_git_refuses_to_remove() {
        let root = std::env::temp_dir().join(format!("pinch-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main = root.join("main");
        std::fs::create_dir_all(&main).unwrap();
        sh(&main, &["init", "-q", "-b", "main"]);
        sh(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let add = |name: &str| {
            let path = root.join(name);
            let args = ["worktree", "add", "-q", "-b", name, path.to_str().unwrap()];
            sh(&main, &args);
            path
        };
        let staged = root.join("staged");

        let locked = add("locked");
        sh(&main, &["worktree", "lock", locked.to_str().unwrap()]);
        assert!(remove(&main, &locked, &staged).is_err());
        assert!(locked.join(".git").exists(), "it is back in place");
        assert!(!staged.exists());

        let edited = add("edited");
        std::fs::write(edited.join("new.txt"), "work").unwrap();
        assert!(remove(&main, &edited, &staged).is_err());
        assert!(edited.join("new.txt").exists());

        let nested = add("nested");
        let lib = nested.join("lib");
        std::fs::create_dir(&lib).unwrap();
        sh(&lib, &["init", "-q"]);
        sh(&lib, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        sh(&nested, &["add", "lib"]);
        sh(&nested, &["commit", "-q", "-m", "submodule"]);
        assert!(remove(&main, &nested, &staged).is_err());
        assert!(lib.join(".git").exists());

        let clean = add("clean");
        assert!(remove(&main, &clean, &staged).unwrap());
        assert!(!clean.exists() && staged.exists());
        assert!(!main.join(".git/worktrees/clean").exists());

        // Without a place to move it to, git deletes the files itself.
        let slow = add("slow");
        assert!(!remove(&main, &slow, &root.join("missing/staged")).unwrap());
        assert!(!slow.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
