//! Docker Compose containers whose project folder is gone, such as test
//! databases started from a worktree an agent has since removed. Compose
//! records the folder in a label, which is what ties a container to an agent.
//!
//! Only talks to an engine that is already running; never starts Docker.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::command;

const WORKING_DIR: &str = "com.docker.compose.project.working_dir";

/// The engine runs with a bare PATH, so look where installers put the CLI.
fn cli(home: &Path) -> Option<PathBuf> {
    [
        PathBuf::from("/usr/local/bin/docker"),
        PathBuf::from("/opt/homebrew/bin/docker"),
        home.join(".orbstack/bin/docker"),
        home.join(".docker/bin/docker"),
        PathBuf::from("/Applications/Docker.app/Contents/Resources/bin/docker"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

#[derive(Debug, Clone)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub working_dir: PathBuf,
    pub writable_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Row {
    #[serde(rename = "ID")]
    id: String,
    names: String,
    state: String,
    labels: String,
    #[serde(default)]
    size: String,
}

/// Compose containers on this machine. `Ok(None)` when Docker is not
/// installed or its engine is not running. Docker walks every container's
/// files to report sizes, so ask for them only when they are shown.
pub fn containers(home: &Path, sizes: bool) -> Result<Option<Vec<Container>>> {
    let Some(docker) = cli(home) else {
        return Ok(None);
    };
    let mut ps = Command::new(docker);
    ps.args(["ps", "--all", "--format", "{{json .}}"]);
    if sizes {
        ps.arg("--size");
    }
    let output = command::run(ps, Duration::from_secs(30))?;
    if !output.status.success() {
        // `Cannot connect to the Docker daemon`: nothing to report.
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut found = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let row: Row = serde_json::from_str(line).context("unexpected docker ps output")?;
        let Some(dir) = label(&row.labels, WORKING_DIR) else {
            continue;
        };
        found.push(Container {
            id: row.id,
            name: row.names,
            running: !matches!(row.state.as_str(), "exited" | "created" | "dead"),
            working_dir: PathBuf::from(dir),
            writable_bytes: parse_size(row.size.split(' ').next().unwrap_or("")),
        });
    }
    Ok(Some(found))
}

/// Remove a stopped container. Docker refuses a running one without `-f`,
/// which is never passed. Its volumes stay.
pub fn remove(home: &Path, id: &str) -> Result<()> {
    let Some(docker) = cli(home) else {
        bail!("Docker is not installed");
    };
    let mut rm = Command::new(docker);
    rm.args(["rm", id]);
    command::stdout(rm, Duration::from_secs(30)).map(|_| ())
}

/// `docker ps` prints labels as `key=value,key=value`.
fn label<'a>(labels: &'a str, key: &str) -> Option<&'a str> {
    labels
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// `12.3MB`, `0B`, `1.5kB`: Docker's decimal units.
fn parse_size(text: &str) -> u64 {
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let Ok(number) = number.parse::<f64>() else {
        return 0;
    };
    let scale = match unit {
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => 1.0,
    };
    (number * scale) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_compose_folder_and_writable_size() {
        let labels =
            "com.docker.compose.project=e2e,com.docker.compose.project.working_dir=/w/e2e,x=1";
        assert_eq!(label(labels, WORKING_DIR), Some("/w/e2e"));
        assert_eq!(label("a=b", WORKING_DIR), None);
        assert_eq!(parse_size("12.5MB"), 12_500_000);
        assert_eq!(parse_size("0B"), 0);
        assert_eq!(parse_size("63kB"), 63_000);
    }
}
