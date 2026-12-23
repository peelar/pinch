//! What agents left on disk: worktrees, scratch folders and containers,
//! with what Pinch can delete on top and what it keeps below.

use pinch_proto::{AgentTool, DiskReport, Harness, Leftover, LeftoverKind, Request, Response};
use rune::{Cursor, El, ImageCache, ScrollSpec, Tx, col, el, row, text};

use super::{
    Dot, Popover, Row, bytes, card, confirm_buttons, duration, error_line, font, header_action,
    icon_button, render_row, section_label,
};
use crate::icons;
use crate::theme::Theme;
use pinch_client::{now_ms, request};

pub fn fetch() -> Option<DiskReport> {
    match request(&Request::Disk { refresh: false }) {
        Ok(Response::Disk { report }) => Some(report),
        _ => None,
    }
}

impl Popover {
    pub fn scan_disk(&mut self, tx: &mut Tx) {
        if let Some(report) = &mut self.disk {
            report.scanning = true;
        }
        self.background(
            || request(&Request::Disk { refresh: true }),
            |s, result, _| match result {
                Ok(Response::Disk { report }) => s.disk = Some(report),
                Ok(Response::Error { message }) => s.snapshot.error = Some(message),
                Err(error) => s.snapshot.error = Some(format!("{error:#}")),
                _ => {}
            },
            tx,
        );
    }

    fn delete(&mut self, ids: Vec<String>, tx: &mut Tx) {
        self.deleting.extend(ids.iter().cloned());
        let mode = self.mode;
        self.background(
            move || {
                let result = request(&Request::DeleteLeftovers { ids: ids.clone() });
                (ids, result, fetch(), super::fetch(mode))
            },
            |s, (ids, result, report, snapshot), _| {
                // One the engine refused shows again, with its reason.
                s.deleting.retain(|id| !ids.contains(id));
                s.apply(snapshot, None);
                s.disk = report.or(s.disk.take());
                s.snapshot.error = match result {
                    Ok(Response::LeftoversDeleted { results }) => {
                        let kept: Vec<String> = results
                            .into_iter()
                            .filter_map(|r| {
                                r.result.err().map(|why| format!("{}: {why}", name(&r.id)))
                            })
                            .collect();
                        (!kept.is_empty()).then(|| format!("Kept {}", kept.join("; ")))
                    }
                    Ok(Response::Error { message }) => Some(message),
                    Err(error) => Some(format!("{error:#}")),
                    _ => None,
                };
            },
            tx,
        );
    }
}

/// The last path component, which is all a row has room for.
fn name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .to_string()
}

/// What the row deletes, named so it reads without the tooltip.
fn title(l: &Leftover) -> String {
    match l.kind {
        // Agents name worktrees with ids, so the branch says more; the
        // subtitle names the repository.
        LeftoverKind::Worktree => {
            let project = l.project.as_deref().map_or_else(|| name(&l.path), name);
            let what = match &l.branch {
                Some(branch) => Some(branch.clone()),
                // Detached, as Codex leaves them: its folder names the task,
                // either itself or, as `<task>/<repo>`, its parent.
                None => {
                    let folder = name(&l.path);
                    if folder == project {
                        std::path::Path::new(&l.path)
                            .parent()
                            .map(|p| name(&p.to_string_lossy()))
                    } else {
                        Some(folder)
                    }
                }
            };
            match what {
                Some(what) => format!("Worktree · {what}"),
                None => format!("Worktree · {project}"),
            }
        }
        LeftoverKind::Folder => match (l.tool, &l.project) {
            // A temporary folder is named after its session's folder, encoded.
            (Some(AgentTool::ClaudeCode), Some(session)) => {
                format!("Temp files · {}", name(session))
            }
            _ => format!("Scratch folder · {}", name(&l.path)),
        },
        LeftoverKind::Container => format!("Docker container · {}", name(&l.path)),
    }
}

/// One section of the list, boxed so its heading's action reads as
/// belonging to the rows inside.
fn section_box(key: &'static str, theme: Theme) -> El {
    card(theme).key(key).mt(8.0).pb(4.0)
}

/// What "Delete all" does, naming only the kinds it touches.
fn delete_all_prompt(items: &[&Leftover]) -> String {
    let has = |kind| items.iter().any(|l| l.kind == kind);
    let stays = match (has(LeftoverKind::Worktree), has(LeftoverKind::Container)) {
        (true, true) => Some("Branches and volumes stay"),
        (true, false) => Some("Branches stay"),
        (false, true) => Some("Volumes stay"),
        (false, false) => None,
    };
    let trash = has(LeftoverKind::Folder).then_some("folders go to the Trash");
    let note = match (stays, trash) {
        (Some(stays), Some(trash)) => format!(" {stays}; {trash}."),
        (Some(stays), None) => format!(" {stays}."),
        (None, Some(_)) => " Folders go to the Trash.".to_string(),
        (None, None) => String::new(),
    };
    format!("Delete only the {} below?{note}", items.len())
}

/// What deleting does to this kind, for its button and tooltip.
fn verb(kind: LeftoverKind) -> (&'static str, &'static str) {
    match kind {
        LeftoverKind::Worktree => ("Delete", "Delete this worktree; its branch stays…"),
        LeftoverKind::Folder => ("Move to Trash", "Move this folder to the Trash…"),
        LeftoverKind::Container => ("Delete", "Delete this container; its volumes stay…"),
    }
}

fn harness(tool: Option<AgentTool>) -> Option<Harness> {
    match tool? {
        AgentTool::ClaudeCode => Some(Harness::ClaudeCode),
        AgentTool::Codex => Some(Harness::Codex),
        AgentTool::Cursor => Some(Harness::Cursor),
        _ => None,
    }
}

/// Rows the list shows: a worktree on its own, and many small things of
/// one kind together, such as one Compose project's containers or every
/// session folder, so they don't bury the worktrees that hold the space.
struct Group<'a> {
    key: String,
    items: Vec<&'a Leftover>,
}

impl Group<'_> {
    fn bytes(&self) -> Option<u64> {
        self.items.iter().map(|l| l.freeable_bytes).sum()
    }

    fn title(&self) -> String {
        let first = self.items[0];
        let n = self.items.len();
        if n == 1 {
            return title(first);
        }
        match first.kind {
            LeftoverKind::Container => format!(
                "{n} Docker containers · {}",
                first
                    .project
                    .as_deref()
                    .map_or_else(|| name(&first.path), name)
            ),
            _ => format!("Temp files · {n} folders"),
        }
    }
}

fn groups<'a>(items: &[&'a Leftover]) -> Vec<Group<'a>> {
    let mut groups: Vec<Group<'a>> = Vec::new();
    for l in items {
        let key = match (l.kind, l.tool) {
            (LeftoverKind::Container, _) => {
                format!("containers:{}", l.project.as_deref().unwrap_or(&l.id))
            }
            (LeftoverKind::Folder, Some(AgentTool::ClaudeCode)) => "sessions".to_string(),
            _ => l.id.clone(),
        };
        match groups.iter_mut().find(|g| g.key == key) {
            Some(group) => group.items.push(l),
            None => groups.push(Group {
                key,
                items: vec![l],
            }),
        }
    }
    // Biggest first; ones still being measured last.
    groups.sort_by_key(|g| std::cmp::Reverse(g.bytes()));
    groups
}

fn group_row(s: &Popover, group: &Group, theme: Theme, images: Option<&ImageCache>) -> El {
    let first = group.items[0];
    let deletable = first.deletable;
    let key = format!("leftover:{}", group.key);
    let mut subtitle: Vec<String> = Vec::new();
    match first.kind {
        LeftoverKind::Worktree => subtitle.extend(first.project.as_deref().map(name)),
        LeftoverKind::Container | LeftoverKind::Folder => {
            subtitle.extend(first.tool.map(|t| t.label().to_string()))
        }
    }
    subtitle.extend(first.reasons.first().cloned());
    let kind = match first.kind {
        LeftoverKind::Worktree => "worktree",
        LeftoverKind::Folder => "folder",
        LeftoverKind::Container => "container",
    };
    let made_by = match first.tool {
        Some(tool) => format!("{} {kind} at {}", tool.label(), first.path),
        None => first.path.clone(),
    };
    let details: Vec<String> = if group.items.len() == 1 {
        std::iter::once(made_by)
            .chain(first.reasons.iter().cloned())
            .collect()
    } else {
        first
            .reasons
            .iter()
            .skip(1)
            .cloned()
            .chain(group.items.iter().take(12).map(|l| name(&l.path)))
            .collect()
    };
    let ids: Vec<String> = group.items.iter().map(|l| l.id.clone()).collect();
    let mut actions = Vec::new();
    let (button, tooltip) = verb(first.kind);
    if deletable {
        let confirm_key = key.clone();
        actions.push(
            icon_button(
                format!("delete-{}", group.key),
                icons::X,
                tooltip,
                theme.danger,
                theme,
            )
            .on_press(move |s: &mut Popover| s.confirm = Some(confirm_key.clone())),
        );
    }
    let confirm = (s.confirm.as_deref() == Some(key.as_str()))
        .then(|| confirm_buttons(&key, button, theme, move |s, tx| s.delete(ids.clone(), tx)));
    let newest = group.items.iter().filter_map(|l| l.modified_ms).max();
    render_row(
        Row {
            key,
            dot: if deletable {
                Dot::Filled(theme.stale)
            } else {
                Dot::Hollow(theme.faint)
            },
            // Same width as the rows' empty icon slot, so titles line up.
            icon: images.zip(harness(first.tool)).map(|(images, h)| {
                el().size(20.0, 20.0)
                    .center()
                    .child(icons::harness(images, Some(h), theme.muted))
            }),
            title: group.title(),
            subtitle: subtitle.join(" · "),
            subtitle_color: if deletable { theme.muted } else { theme.faint },
            details: Some(details),
            primary: group.bytes().map_or_else(|| "…".into(), bytes),
            secondary: newest
                .map(|ms| duration(now_ms().saturating_sub(ms)))
                .unwrap_or_default(),
            share: None,
            actions_visible: false,
        },
        actions,
        confirm,
        theme,
    )
}

/// The rest are a `pinch disk --all` away.
const KEPT_ROWS: usize = 8;

pub fn view(s: &Popover, theme: Theme, images: Option<&ImageCache>) -> El {
    let report = s.disk.as_ref();
    let scanning = report.is_some_and(|r| r.scanning);
    let (deletable, kept): (Vec<&Leftover>, Vec<&Leftover>) = report
        .map(|r| {
            r.leftovers
                .iter()
                .filter(|l| !s.deleting.contains(&l.id))
                .partition(|l| l.deletable)
        })
        .unwrap_or_default();
    let total = |items: &[&Leftover]| {
        let known = items.iter().filter_map(|l| l.freeable_bytes).sum::<u64>();
        let unknown = items.iter().any(|l| l.freeable_bytes.is_none());
        format!("{}{}", bytes(known), if unknown { "+" } else { "" })
    };
    let summary = match report.and_then(|r| r.scanned_at_ms) {
        None if scanning => "Looking at what agents left behind…".to_string(),
        None => "Not scanned yet".to_string(),
        Some(_) if scanning => "Measuring sizes…".to_string(),
        Some(at) => format!(
            "Scanned {} ago · {} kept with unsaved or recent work",
            duration(now_ms().saturating_sub(at)),
            kept.len()
        ),
    };
    let status = if !s.deleting.is_empty() {
        Some("Deleting…")
    } else if scanning {
        Some("Scanning…")
    } else {
        None
    };
    let action = match status {
        Some(status) => text(status).font(font(11.0, 400.0)).color(theme.faint),
        None => header_action("disk-scan", "Scan".into(), theme.muted, theme)
            .on_press(|s: &mut Popover, tx: &mut Tx| s.scan_disk(tx)),
    };
    let mut view = col().shrink().min_h(0.0).child(
        row()
            .px(16.0)
            .pb(8.0)
            .gap(8.0)
            .center_y()
            .child(
                text(summary)
                    .font(font(11.0, 400.0))
                    .color(theme.muted)
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            )
            .child(action),
    );
    if let Some(error) = &s.snapshot.error {
        view = view.child(error_line(error, theme).px(16.0).pb(8.0));
    }

    let mut list = col().key("disk-list").pb(8.0);
    if !deletable.is_empty() {
        let ids: Vec<String> = deletable.iter().map(|l| l.id.clone()).collect();
        let header = section_label(format!("SAFE TO DELETE · {}", deletable.len()), theme)
            .child(el().grow(1.0))
            .child(
                header_action(
                    "delete-all",
                    format!("Delete these {} · {}", deletable.len(), total(&deletable)),
                    theme.danger,
                    theme,
                )
                .on_press(|s: &mut Popover| s.confirm = Some("delete-all".into())),
            );
        let mut safe = section_box("disk-safe", theme).child(header);
        if s.confirm.as_deref() == Some("delete-all") {
            safe = safe.child(
                row()
                    .px(16.0)
                    .pb(4.0)
                    .center_y()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(delete_all_prompt(&deletable))
                            .font(font(11.0, 400.0))
                            .color(theme.muted)
                            .wrap()
                            .grow(1.0)
                            .shrink(),
                    )
                    .child(confirm_buttons(
                        "delete-all",
                        "Delete",
                        theme,
                        move |s, tx| s.delete(ids.clone(), tx),
                    )),
            );
        }
        list = list.child(
            safe.children(
                groups(&deletable)
                    .iter()
                    .map(|g| group_row(s, g, theme, images)),
            ),
        );
    } else if report.is_some_and(|r| r.scanned_at_ms.is_some()) {
        list = list.child(
            text("Nothing is safe to delete.")
                .font(font(12.0, 400.0))
                .color(theme.faint)
                .px(16.0)
                .py(12.0),
        );
    }
    if !kept.is_empty() {
        let mut kept_box = section_box("disk-kept", theme)
            .child(
                section_label(format!("KEPT · {}", kept.len()), theme)
                    .child(el().grow(1.0))
                    .child(
                        text(total(&kept))
                            .font(font(11.0, 400.0))
                            .color(theme.faint),
                    ),
            )
            .children(
                groups(&kept)
                    .iter()
                    .take(KEPT_ROWS)
                    .map(|g| group_row(s, g, theme, images)),
            );
        let rows = groups(&kept).len();
        if rows > KEPT_ROWS {
            kept_box = kept_box.child(
                text(format!(
                    "{} more · {} disk --all lists them",
                    rows - KEPT_ROWS,
                    pinch_client::installation::cli_name()
                ))
                .font(font(11.0, 400.0))
                .color(theme.faint)
                .px(16.0)
                .pt(4.0),
            );
        }
        list = list.child(kept_box);
    }
    for note in report.map(|r| r.notes.as_slice()).unwrap_or_default() {
        list = list.child(
            text(note.clone())
                .font(font(11.0, 400.0))
                .color(theme.faint)
                .wrap()
                .px(16.0)
                .pt(8.0),
        );
    }
    view.child(
        col()
            .shrink()
            .min_h(0.0)
            .child(list)
            .scroll(ScrollSpec::default())
            .cursor(Cursor::Default),
    )
}
