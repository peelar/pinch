//! Release notes from the bundled CHANGELOG.md, and which version's notes the
//! user has already seen.

use std::ops::Range;
use std::path::PathBuf;

use pinch_client::onboarding;

const CHANGELOG: &str = include_str!("../../../CHANGELOG.md");
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: Vec<Note>,
}

/// One changelog entry: its first line, then the paragraphs after it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Note {
    pub title: Text,
    pub body: Option<Text>,
}

/// Text with Markdown markers removed. Ranges are byte offsets into `text`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Text {
    pub text: String,
    pub bold: Vec<Range<usize>>,
    pub code: Vec<Range<usize>>,
}

/// Every release in the changelog, newest first.
pub fn releases() -> Vec<Release> {
    parse(CHANGELOG)
}

/// Releases newer than `seen`, or the current one when there are none.
pub fn since(seen: Option<&str>) -> Vec<Release> {
    let mut all = releases();
    let newer: Vec<Release> = match seen.and_then(semver) {
        Some(seen) => all
            .iter()
            .filter(|r| semver(&r.version).is_some_and(|v| v > seen))
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    if newer.is_empty() {
        all.truncate(1);
        all
    } else {
        newer
    }
}

fn marker() -> PathBuf {
    pinch_client::home().join("seen-version")
}

/// What the What's new screen shows, read once when the UI starts.
#[derive(Debug, Clone, Default)]
pub struct WhatsNew {
    /// The notes arrived with an update and haven't been opened yet.
    pub unread: bool,
    pub releases: Vec<Release>,
}

/// A fresh install records the current version and has nothing unread;
/// someone who used Pinch before this feature existed gets the current notes.
pub fn load() -> WhatsNew {
    let seen = std::fs::read_to_string(marker())
        .ok()
        .map(|s| s.trim().to_string());
    let unread = match &seen {
        Some(seen) => semver(seen) < semver(VERSION),
        None if onboarding::needed() => {
            mark_seen();
            false
        }
        None => true,
    };
    WhatsNew {
        unread,
        releases: since(seen.as_deref()),
    }
}

pub fn mark_seen() {
    let path = marker();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, VERSION);
}

fn semver(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.trim().splitn(3, '.').map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn parse(changelog: &str) -> Vec<Release> {
    let mut releases: Vec<Release> = Vec::new();
    // Raw Markdown of the entry being read; a blank line inside it starts a
    // new paragraph.
    let mut entry: Option<String> = None;
    let mut blank = false;
    let finish = |entry: &mut Option<String>, releases: &mut Vec<Release>| {
        if let (Some(raw), Some(release)) = (entry.take(), releases.last_mut()) {
            release.notes.push(note(&raw));
        }
    };
    for line in changelog.lines() {
        if let Some(version) = line.strip_prefix("## ") {
            finish(&mut entry, &mut releases);
            releases.push(Release {
                version: version.trim().to_string(),
                notes: Vec::new(),
            });
        } else if line.starts_with('#') {
            finish(&mut entry, &mut releases);
        } else if let Some(item) = line.strip_prefix("- ") {
            finish(&mut entry, &mut releases);
            entry = Some(strip_commit(item).to_string());
        } else if line.trim().is_empty() {
            blank = true;
            continue;
        } else if let Some(raw) = &mut entry
            && (line.starts_with("  ") || !blank)
        {
            raw.push_str(if blank { "\n" } else { " " });
            raw.push_str(line.trim());
        } else {
            // Prose outside a list, such as the first release's summary.
            finish(&mut entry, &mut releases);
            entry = Some(line.trim().to_string());
        }
        blank = false;
    }
    finish(&mut entry, &mut releases);
    releases
}

/// Changesets prefix each entry with the commit that added it.
fn strip_commit(item: &str) -> &str {
    match item.split_once(": ") {
        Some((hash, rest)) if hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
            rest
        }
        _ => item,
    }
}

/// The title is the entry's first line; a single-paragraph entry from before
/// titles were required is all title.
fn note(raw: &str) -> Note {
    match raw.split_once('\n') {
        Some((title, body)) => Note {
            title: inline(title),
            body: Some(inline(body)),
        },
        None => Note {
            title: inline(raw),
            body: None,
        },
    }
}

/// Remove `` `code` `` and `**bold**` markers, recording where they were.
fn inline(raw: &str) -> Text {
    let mut note = Text::default();
    let mut rest = raw;
    while !rest.is_empty() {
        let (marker, ranges) = if rest.starts_with("**") {
            ("**", &mut note.bold)
        } else if rest.starts_with('`') {
            ("`", &mut note.code)
        } else {
            let next = rest
                .find(['`', '*'])
                .filter(|&i| i > 0)
                .unwrap_or_else(|| rest.chars().next().map_or(0, char::len_utf8));
            note.text.push_str(&rest[..next]);
            rest = &rest[next..];
            continue;
        };
        let body = &rest[marker.len()..];
        match body.find(marker) {
            Some(end) if end > 0 => {
                let start = note.text.len();
                note.text.push_str(&body[..end]);
                ranges.push(start..note.text.len());
                rest = &body[end + marker.len()..];
            }
            _ => {
                note.text.push_str(marker);
                rest = body;
            }
        }
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_section_is_this_version() {
        assert_eq!(releases()[0].version, VERSION);
    }

    #[test]
    fn every_release_has_notes() {
        for release in releases() {
            assert!(semver(&release.version).is_some(), "{}", release.version);
            assert!(
                !release.notes.is_empty(),
                "{} has no notes",
                release.version
            );
        }
    }

    #[test]
    fn entries_lose_their_commit_and_markdown() {
        let releases = parse(
            "# pinch\n\n## 1.2.0\n\n### Minor Changes\n\n- 0e5a554: Run `pinch load` from **Configuration** ×.\n  It wraps.\n\n  A second paragraph.\n- Plain entry: kept\n\n## 1.1.0\n\nInitial release: one\nline.\n",
        );
        assert_eq!(releases.len(), 2);
        let note = &releases[0].notes[0];
        let title = &note.title;
        assert_eq!(title.text, "Run pinch load from Configuration ×. It wraps.");
        assert_eq!(&title.text[title.code[0].clone()], "pinch load");
        assert_eq!(&title.text[title.bold[0].clone()], "Configuration");
        assert_eq!(note.body.as_ref().unwrap().text, "A second paragraph.");
        assert_eq!(releases[0].notes[1].title.text, "Plain entry: kept");
        assert_eq!(releases[0].notes[1].body, None);
        assert_eq!(
            releases[1].notes[0].title.text,
            "Initial release: one line."
        );
    }

    #[test]
    fn unmatched_markers_stay_as_text() {
        assert_eq!(inline("2 * 3 and `x").text, "2 * 3 and `x");
    }

    #[test]
    fn since_lists_what_is_newer_or_else_the_latest() {
        let all = releases();
        assert_eq!(since(None), all[..1]);
        assert_eq!(since(Some(VERSION)), all[..1]);
        assert_eq!(since(Some(&all[2].version)), all[..2]);
    }
}
