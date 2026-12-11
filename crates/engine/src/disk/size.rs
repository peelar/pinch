//! How much space removing a folder would actually free.
//!
//! `du` counts every file, but package managers such as pnpm hard-link the
//! same file into many checkouts. Deleting one checkout then only drops a
//! link. A file counts here only when all of its links are inside the folder.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub freeable_bytes: u64,
    /// Newest modification time of anything inside, in milliseconds.
    pub newest_ms: Option<u64>,
}

pub fn measure(root: &Path) -> Usage {
    let Ok(meta) = root.symlink_metadata() else {
        return Usage::default();
    };
    let device = meta.dev();
    let mut usage = Usage::default();
    // (device, inode) → (links seen inside, total links, bytes).
    let mut shared: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    let note = |meta: &std::fs::Metadata, usage: &mut Usage| {
        let ms = meta.mtime().max(0) as u64 * 1000;
        usage.newest_ms = Some(usage.newest_ms.map_or(ms, |n| n.max(ms)));
    };
    note(&meta, &mut usage);
    usage.freeable_bytes += meta.blocks() * 512;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            // Another volume mounted inside is not freed with this folder.
            if meta.dev() != device {
                continue;
            }
            note(&meta, &mut usage);
            let bytes = meta.blocks() * 512;
            if meta.is_dir() {
                usage.freeable_bytes += bytes;
                stack.push(entry.path());
            } else if meta.nlink() <= 1 {
                usage.freeable_bytes += bytes;
            } else {
                let seen =
                    shared
                        .entry((meta.dev(), meta.ino()))
                        .or_insert((0, meta.nlink(), bytes));
                seen.0 += 1;
            }
        }
    }
    usage.freeable_bytes += shared
        .values()
        .filter(|(seen, links, _)| seen >= links)
        .map(|(_, _, bytes)| bytes)
        .sum::<u64>();
    usage
}

/// Ask macOS to deprioritize this thread's disk reads, so a scan never makes
/// the user's own work slower.
pub fn throttle_this_thread() {
    #[cfg(target_os = "macos")]
    {
        // From <sys/resource.h>; the libc crate does not export these.
        const IOPOL_TYPE_DISK: libc::c_int = 0;
        const IOPOL_SCOPE_THREAD: libc::c_int = 1;
        const IOPOL_THROTTLE: libc::c_int = 3;
        unsafe extern "C" {
            fn setiopolicy_np(
                iotype: libc::c_int,
                scope: libc::c_int,
                policy: libc::c_int,
            ) -> libc::c_int;
        }
        // SAFETY: plain syscall wrapper with integer arguments; failure only
        // means the scan runs at normal priority.
        unsafe {
            setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_links_count_only_when_every_link_is_inside() {
        let dir = std::env::temp_dir().join(format!("pinch-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let inside = dir.join("checkout");
        let store = dir.join("store");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        let big = vec![7u8; 256 * 1024];
        std::fs::write(store.join("shared"), &big).unwrap();
        std::fs::hard_link(store.join("shared"), inside.join("linked")).unwrap();
        std::fs::write(inside.join("own"), &big).unwrap();
        std::fs::write(inside.join("pair-a"), &big).unwrap();
        std::fs::hard_link(inside.join("pair-a"), inside.join("pair-b")).unwrap();

        let usage = measure(&inside);
        let file = std::fs::metadata(inside.join("own")).unwrap().blocks() * 512;
        let dir_bytes = std::fs::metadata(&inside).unwrap().blocks() * 512;
        // `own` and the pair (one copy) are freed; the store link is not.
        assert_eq!(usage.freeable_bytes, dir_bytes + 2 * file);
        assert!(usage.newest_ms.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
