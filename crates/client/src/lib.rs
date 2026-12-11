//! Talking to the engine: where its files live, one blocking request per
//! connection, and starting the engine on demand when nobody is home.

pub mod installation;
pub mod onboarding;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use pinch_proto::{PROTOCOL_VERSION, Request, Response};

/// Everything pinch keeps on disk: socket, state, logs. `PINCH_HOME`
/// overrides the default `~/.pinch` (handy for tests).
pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("PINCH_HOME") {
        return PathBuf::from(dir);
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join(installation::state_directory())
}

pub fn socket_path() -> PathBuf {
    home().join("pinchd.sock")
}

pub fn logs_dir() -> PathBuf {
    home().join("logs")
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The main checkout `start` belongs to, shared by all of its worktrees: the
/// parent of git's common directory. Outside a repository there is none.
pub fn project_root(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let git = dir.join(".git");
        if git.is_dir() {
            return Some(dir.to_path_buf());
        }
        if !git.is_file() {
            continue;
        }
        // A worktree's `.git` file names its git directory, whose `commondir`
        // points at the main checkout's `.git`. Submodules have no `commondir`.
        let common = std::fs::read_to_string(&git)
            .ok()
            .and_then(|s| s.trim().strip_prefix("gitdir:").map(|p| dir.join(p.trim())))
            .and_then(|git_dir| {
                let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
                std::fs::canonicalize(git_dir.join(common.trim())).ok()
            });
        return Some(
            common
                .and_then(|c| c.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| dir.to_path_buf()),
        );
    }
    None
}

/// A sibling executable of the running one (`pinchd` next to `pinch`, both
/// inside `Pinch.app/Contents/MacOS` once bundled).
pub fn sibling_exe(name: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let path = exe.parent().context("executable has no parent")?.join(name);
    if !path.exists() {
        bail!("can't find {name} next to {}", exe.display());
    }
    Ok(path)
}

/// Send one request to a running engine.
pub fn request(req: &Request) -> Result<Response> {
    let mut stream = UnixStream::connect(socket_path()).context("engine is not running")?;
    // Deleting removes whole checkouts one after another; let it finish.
    let timeout = match req {
        Request::DeleteLeftovers { .. } => None,
        _ => Some(Duration::from_secs(30)),
    };
    stream.set_read_timeout(timeout)?;
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    if reply.is_empty() {
        bail!("engine closed the connection without replying");
    }
    Ok(serde_json::from_str(&reply)?)
}

fn engine_alive() -> bool {
    matches!(
        request(&Request::Hello {
            version: PROTOCOL_VERSION
        }),
        Ok(Response::Hello { version }) if version == PROTOCOL_VERSION
    )
}

/// Like [`request`], but starts the engine first if it isn't running.
pub fn request_autostart(req: &Request) -> Result<Response> {
    ensure_engine()?;
    request(req)
}

pub fn ensure_engine() -> Result<()> {
    if engine_alive() {
        return Ok(());
    }
    start_engine(&sibling_exe("pinchd")?)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if engine_alive() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!(
        "engine did not come up; see {}",
        home().join("pinchd.log").display()
    )
}

fn start_engine(exe: &Path) -> Result<()> {
    std::fs::create_dir_all(home())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home().join("pinchd.log"))?;
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // SAFETY: setsid is async-signal-safe, which is all pre_exec may call. It
    // detaches the engine from this terminal so it outlives the caller.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("failed to launch pinchd")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_share_the_main_checkout_as_project() {
        let root = std::env::temp_dir().join(format!("pinch-project-{}", std::process::id()));
        let main = root.join("main");
        let worktree = root.join("worktrees/feature");
        std::fs::create_dir_all(main.join(".git/worktrees/feature")).unwrap();
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(main.join(".git/worktrees/feature/commondir"), "../..\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}\n",
                main.join(".git/worktrees/feature").display()
            ),
        )
        .unwrap();
        let main = std::fs::canonicalize(&main).unwrap();

        assert_eq!(project_root(&main.join("src")), Some(main.clone()));
        assert_eq!(project_root(&worktree.join("src")), Some(main));
        assert_eq!(project_root(Path::new("/")), None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
