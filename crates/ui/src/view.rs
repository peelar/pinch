//! The popover: a live list of processes with pending decisions on top, and
//! a log view you drill into.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinch_client::{now_ms, onboarding, request, request_autostart};
use pinch_proto::{
    AppUsage, Close, Decision, DecisionAnswer, DiskReport, DiskSummary, NotificationStatus, Origin,
    ProcessGroup, ProcessInfo, ProcessKind, Request, Response, Settings, Strain, StrainCause,
    SystemMetrics, Workload, app_name,
};
use rune::{
    AppHandle, Color, Cursor, Cx, El, Family, ImageCache, ScrollSpec, Span, TextStyle, Tx, col, el,
    rich, row, text,
};

use crate::icons;
use crate::process_list::ProcessList;
use crate::resources::{self, Measure};
use crate::theme::{self, Theme};
use crate::whats_new::{self, WhatsNew};

mod disk;

pub const WIDTH: f32 = 400.0;
const LOG_HEIGHT: f32 = 520.0;
const CONFIGURATION_HEIGHT: f32 = 400.0;
const WHATS_NEW_HEIGHT: f32 = 480.0;
const MIN_HEIGHT: f32 = 240.0;
const MAX_HEIGHT: f32 = 640.0;
const MONO: Family = Family::Named("Menlo");

/// How many apps the usage screen lists.
const USAGE_ROWS: usize = 10;
/// How many apps the main list's Heavy apps section shows at most.
const HEAVY_ROWS: usize = 4;

/// Text at Pinch's line height: the golden ratio, as GPUI set it.
pub fn font(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(size * 1.618)
}

fn mono(size: f32, weight: f32) -> TextStyle {
    font(size, weight).family(MONO)
}

#[derive(Default, Clone)]
pub struct Snapshot {
    pub loading: bool,
    pub system: SystemMetrics,
    pub notifications: NotificationStatus,
    pub updates: pinch_proto::UpdateStatus,
    pub processes: Vec<ProcessInfo>,
    pub decisions: Vec<Decision>,
    pub apps: Vec<AppUsage>,
    pub workloads: Vec<Workload>,
    pub strain: Option<Strain>,
    pub settings: Settings,
    pub disk: DiskSummary,
    pub error: Option<String>,
    /// Offer to install the pinch skill into detected agent harnesses.
    pub onboarding: bool,
}

/// How this process was launched.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Hidden panel kept warm by the engine and shown from the menu bar.
    Resident,
    /// Development preview: an ordinary window that stays open on blur.
    Dev,
    /// One-shot window that quits when dismissed.
    Standalone,
}

pub fn fetch(mode: Mode) -> Snapshot {
    let onboarding = onboarding::needed() && !onboarding::detect().is_empty();
    let response = if mode == Mode::Standalone {
        request_autostart(&Request::Snapshot)
    } else {
        request(&Request::Snapshot)
    };
    let snapshot = match response {
        Ok(Response::Snapshot {
            processes,
            decisions,
            system,
            notifications,
            updates,
            apps,
            settings,
            workloads,
            strain,
            disk,
            ..
        }) => Snapshot {
            loading: false,
            system,
            notifications,
            updates,
            processes,
            decisions,
            apps,
            workloads,
            strain,
            settings,
            disk,
            error: None,
            onboarding,
        },
        Ok(Response::Error { message }) => Snapshot {
            error: Some(message),
            onboarding,
            ..Default::default()
        },
        Ok(_) => Snapshot::default(),
        Err(e) => Snapshot {
            error: Some(format!("{e:#}")),
            onboarding,
            ..Default::default()
        },
    };
    // Finder icons render here, off the UI thread.
    icons::prepare_app_icons(snapshot.apps.iter().filter_map(|a| a.app_bundle.as_deref()));
    snapshot
}

pub use disk::fetch as fetch_disk;

pub fn fetch_logs(name: &str) -> Option<String> {
    match request(&Request::Logs {
        name: name.to_string(),
        tail: Some(300),
    }) {
        Ok(Response::Logs { text }) => Some(text),
        _ => None,
    }
}

/// Something using the Mac's CPU or memory that the user can act on.
#[derive(Clone, Copy)]
pub enum Usage<'a> {
    App(&'a AppUsage),
    Workload(&'a Workload),
}

impl Usage<'_> {
    fn value(self, measure: Measure) -> f64 {
        let (cpu, memory) = match self {
            Self::App(a) => (a.cpu_percent, a.memory_bytes),
            Self::Workload(w) => (w.cpu_percent, w.memory_bytes),
        };
        match measure {
            Measure::Cpu => f64::from(cpu),
            Measure::Memory => memory as f64,
        }
    }
}

/// Apps and workloads, heaviest first by `measure`.
pub fn usage_rows(snapshot: &Snapshot, measure: Measure) -> Vec<Usage<'_>> {
    let mut rows: Vec<Usage> = snapshot
        .apps
        .iter()
        .map(Usage::App)
        .chain(snapshot.workloads.iter().map(Usage::Workload))
        .collect();
    if measure == Measure::Cpu {
        // Idle apps are noise when looking for what burns CPU.
        rows.retain(|u| u.value(Measure::Cpu) >= 0.5);
    }
    rows.sort_by(|a, b| b.value(measure).total_cmp(&a.value(measure)));
    rows
}

/// How many causes the list leads with while the Mac is strained.
const CAUSE_ROWS: usize = 3;

/// What the Mac is struggling under: while it is strained, the few heaviest
/// things the user can stop or quit, by the resource that is short.
pub fn causes(snapshot: &Snapshot) -> Vec<Usage<'_>> {
    let Some(strain) = snapshot.strain else {
        return Vec::new();
    };
    let measure = strain_measure(strain);
    let enough = match measure {
        Measure::Memory => (512u64 << 20) as f64,
        Measure::Cpu => 50.0,
    };
    let mut rows = usage_rows(snapshot, measure);
    rows.retain(|u| {
        u.value(measure) >= enough
            && match u {
                Usage::App(a) => a.close.is_some(),
                Usage::Workload(_) => true,
            }
    });
    rows.truncate(CAUSE_ROWS);
    rows
}

fn strain_measure(strain: Strain) -> Measure {
    match strain.cause {
        StrainCause::Memory => Measure::Memory,
        StrainCause::Cpu => Measure::Cpu,
    }
}

/// Ports of the servers an app runs itself.
pub struct AppServers {
    ports: Vec<u16>,
}

/// The Apps section: heavy apps, plus each app that runs a server itself,
/// so those servers appear under the app instead of in Servers.
pub fn app_entries(
    snapshot: &Snapshot,
    list: &ProcessList<'_>,
) -> Vec<(AppUsage, Option<AppServers>)> {
    let mut entries: Vec<(AppUsage, Option<AppServers>)> = heavy_apps(&snapshot.apps)
        .into_iter()
        .map(|a| (a.clone(), None))
        .collect();
    let users = |a: &AppUsage, path: &str| {
        a.app_bundle.as_deref() == Some(path)
            && !matches!(a.instance, Some(pinch_proto::Instance::Automated { .. }))
    };
    let mut paths: Vec<&str> = list
        .recognized
        .iter()
        .filter_map(|(_, p)| p.app.as_deref())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    for path in paths {
        let servers: Vec<&ProcessInfo> = list
            .recognized
            .iter()
            .map(|(_, p)| *p)
            .filter(|p| p.app.as_deref() == Some(path))
            .collect();
        let mut ports: Vec<u16> = servers.iter().flat_map(|p| p.ports.clone()).collect();
        ports.sort_unstable();
        ports.dedup();
        let runs = AppServers { ports };
        if let Some(entry) = entries.iter_mut().find(|(a, _)| users(a, path)) {
            entry.1 = Some(runs);
            continue;
        }
        // Light apps are absent from the heavy list; use the full usage
        // reading, or failing that what their servers use.
        let app = snapshot
            .apps
            .iter()
            .find(|a| users(a, path))
            .cloned()
            .unwrap_or_else(|| AppUsage {
                name: app_name(path).to_string(),
                app_bundle: Some(path.to_string()),
                close: None,
                instance: None,
                process_count: servers.len() as u32,
                cpu_percent: servers
                    .iter()
                    .filter_map(|p| p.metrics)
                    .map(|m| m.cpu_percent)
                    .sum(),
                memory_bytes: servers
                    .iter()
                    .filter_map(|p| p.metrics)
                    .map(|m| m.memory_bytes)
                    .sum(),
            });
        entries.push((app, Some(runs)));
    }
    entries
}

/// Apps worth a place beside the dev servers: an agent's browser, or
/// anything using a lot of memory or CPU. Not a full activity monitor.
pub fn heavy_apps(apps: &[AppUsage]) -> Vec<&AppUsage> {
    let mut heavy: Vec<&AppUsage> = apps
        .iter()
        .filter(|a| {
            matches!(a.instance, Some(pinch_proto::Instance::Automated { .. }))
                || a.memory_bytes >= 1 << 30
                || a.cpu_percent >= 25.0
        })
        .collect();
    // Heaviest first, with instances of one app (yours, an agent's) together.
    let app_key = |a: &AppUsage| a.app_bundle.clone().unwrap_or_else(|| a.name.clone());
    let peak = |a: &AppUsage| {
        let key = app_key(a);
        apps.iter()
            .filter(|other| app_key(other) == key)
            .map(|other| other.memory_bytes)
            .max()
            .unwrap_or(0)
    };
    heavy.sort_by_key(|a| {
        (
            std::cmp::Reverse(peak(a)),
            app_key(a),
            std::cmp::Reverse(a.memory_bytes),
        )
    });
    heavy.truncate(HEAVY_ROWS);
    heavy
}

#[derive(Clone, PartialEq, Debug)]
pub enum Screen {
    List,
    Configuration,
    WhatsNew,
    Logs { name: String, text: String },
    Usage(Measure),
    Disk,
}

impl Screen {
    /// Running and Disk sit side by side; the rest open from them.
    fn is_tab(&self) -> bool {
        matches!(self, Screen::List | Screen::Disk)
    }
}

pub struct Popover {
    pub mode: Mode,
    pub snapshot: Snapshot,
    pub screen: Screen,
    /// The tab the other screens return to.
    tab: Screen,
    answering: bool,
    /// The row whose Stop, Quit, or Close is awaiting confirmation.
    confirm: Option<String>,
    /// Which log the poller should refresh, shared with its thread.
    pub logs_for: Arc<Mutex<Option<String>>>,
    /// The last disk report; the poller refreshes it while Disk is open.
    pub disk: Option<DiskReport>,
    pub disk_open: Arc<AtomicBool>,
    /// Leftovers being deleted, hidden until the engine answers.
    deleting: HashSet<String>,
    pub images: Option<ImageCache>,
    pub handle: Option<AppHandle<Popover>>,
    /// Whether the window has keyboard focus.
    pub focused: bool,
    /// When blur last hid the resident panel.
    pub closed_at: Option<Instant>,
    pub whats_new: WhatsNew,
}

impl Popover {
    pub fn new(mode: Mode, snapshot: Snapshot) -> Self {
        Self {
            mode,
            snapshot,
            screen: Screen::List,
            tab: Screen::List,
            answering: false,
            confirm: None,
            logs_for: Arc::default(),
            disk: None,
            disk_open: Arc::default(),
            deleting: HashSet::new(),
            images: None,
            handle: None,
            focused: false,
            closed_at: None,
            whats_new: WhatsNew::default(),
        }
    }

    pub fn recently_closed(&self) -> bool {
        self.closed_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
    }

    /// Hide the resident panel, or quit a standalone window.
    pub fn dismiss(&mut self, tx: &mut Tx) {
        match self.mode {
            Mode::Resident => {
                if let Some(handle) = &self.handle
                    && handle.is_visible()
                {
                    self.closed_at = Some(Instant::now());
                    handle.hide();
                }
            }
            Mode::Dev | Mode::Standalone => tx.quit(),
        }
    }

    pub fn apply(&mut self, snapshot: Snapshot, logs: Option<String>) {
        self.snapshot = snapshot;
        if let (Screen::Logs { text, .. }, Some(fresh)) = (&mut self.screen, logs) {
            *text = fresh;
        }
    }

    fn set_screen(&mut self, screen: Screen) {
        *self.logs_for.lock().unwrap_or_else(|e| e.into_inner()) = match &screen {
            Screen::Logs { name, .. } => Some(name.clone()),
            _ => None,
        };
        self.disk_open
            .store(screen == Screen::Disk, Ordering::Relaxed);
        self.confirm = None;
        if screen.is_tab() {
            self.tab = screen.clone();
        }
        self.screen = screen;
    }

    /// Run `work` off the UI thread, then `done` with its result.
    fn background<R: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> R + Send + 'static,
        done: impl FnOnce(&mut Popover, R, &mut Tx) + Send + 'static,
        tx: &mut Tx,
    ) {
        match self.handle.clone() {
            Some(handle) => {
                std::thread::spawn(move || {
                    let result = work();
                    handle.update(move |s, tx| done(s, result, tx));
                });
            }
            // Headless tests have no running app to post back to.
            None => {
                let result = work();
                done(self, result, tx);
            }
        }
    }

    /// Send a request in the background, then refresh straight away.
    fn send(&mut self, req: Request, tx: &mut Tx) {
        let return_to_list = matches!(&req, Request::Stop { .. } | Request::Clear { .. });
        let mode = self.mode;
        self.background(
            move || {
                let result = request(&req);
                (result, fetch(mode))
            },
            move |s, (result, mut snapshot), _| {
                let show_list = return_to_list
                    && matches!(&result, Ok(Response::Ok | Response::Process { .. }));
                match result {
                    Ok(Response::Error { message }) => snapshot.error = Some(message),
                    Err(error) => snapshot.error = Some(format!("{error:#}")),
                    _ => {}
                }
                s.apply(snapshot, None);
                if show_list {
                    s.back();
                }
            },
            tx,
        );
    }

    /// Install the skill for every detected harness (or just dismiss), then refresh.
    fn finish_onboarding(&mut self, install: bool, tx: &mut Tx) {
        let mode = self.mode;
        self.background(
            move || {
                if install {
                    for h in onboarding::detect() {
                        let _ = onboarding::install(&h);
                    }
                }
                onboarding::mark_done();
                fetch(mode)
            },
            |s, snapshot, _| s.apply(snapshot, None),
            tx,
        );
    }

    fn stop_stale(&mut self, decisions: Vec<Decision>, tx: &mut Tx) {
        if self.answering {
            return;
        }
        self.answering = true;
        let mode = self.mode;
        self.background(
            move || {
                let mut errors = Vec::new();
                for decision in decisions {
                    // A notification or renewed activity may have resolved this item.
                    match request(&Request::Snapshot) {
                        Ok(Response::Snapshot { decisions, .. })
                            if !decisions.iter().any(|d| d.id == decision.id) =>
                        {
                            continue;
                        }
                        _ => {}
                    }
                    let error = match request(&Request::Answer {
                        decision: decision.id,
                        answer: DecisionAnswer::Kill,
                    }) {
                        Ok(Response::Ok) => None,
                        Ok(Response::Error { message }) => Some(message),
                        Err(error) => Some(format!("{error:#}")),
                        _ => Some("Unexpected response".into()),
                    };
                    if let Some(error) = error {
                        errors.push(format!("{}: {error}", decision.process_name));
                    }
                }
                let mut snapshot = fetch(mode);
                if !errors.is_empty() {
                    snapshot.error = Some(errors.join("; "));
                }
                snapshot
            },
            |s, snapshot, _| {
                s.answering = false;
                s.apply(snapshot, None);
            },
            tx,
        );
    }

    fn open_logs(&mut self, name: String) {
        let text = fetch_logs(&name).unwrap_or_default();
        self.set_screen(Screen::Logs { name, text });
    }

    /// Start from the list each time the resident panel is shown again.
    pub fn reopen(&mut self) {
        self.set_screen(Screen::List);
    }

    pub fn open_usage(&mut self, measure: Measure, _: &mut Tx) {
        self.set_screen(Screen::Usage(measure));
    }

    pub fn open_disk(&mut self, tx: &mut Tx) {
        self.set_screen(Screen::Disk);
        self.background(
            disk::fetch,
            |s, report, _| s.disk = report.or(s.disk.take()),
            tx,
        );
    }

    fn close_app(&mut self, app: &AppUsage, tx: &mut Tx) {
        self.confirm = None;
        match app.close {
            Some(Close::Terminate { pid, started_at_s }) => {
                self.send(Request::TerminateApp { pid, started_at_s }, tx);
            }
            _ => {
                if let Err(error) = resources::quit(app) {
                    self.snapshot.error = Some(error);
                }
            }
        }
    }

    fn open_whats_new(&mut self) {
        self.set_screen(Screen::WhatsNew);
        if self.whats_new.unread {
            self.dismiss_whats_new();
        }
    }

    fn dismiss_whats_new(&mut self) {
        self.whats_new.unread = false;
        whats_new::mark_seen();
    }

    fn back(&mut self) {
        self.set_screen(self.tab.clone());
    }

    pub fn escape(&mut self, tx: &mut Tx) {
        if self.confirm.take().is_some() {
            return;
        }
        match self.screen {
            Screen::Logs { .. } | Screen::Configuration | Screen::WhatsNew | Screen::Usage(_) => {
                self.back()
            }
            Screen::List | Screen::Disk => self.dismiss(tx),
        }
    }

    fn check_for_updates(&mut self, tx: &mut Tx) {
        match request(&Request::CheckForUpdates) {
            Ok(Response::Ok) => self.dismiss(tx),
            Ok(Response::Error { message }) => self.snapshot.error = Some(message),
            Err(error) => self.snapshot.error = Some(error.to_string()),
            _ => {}
        }
    }

    fn toggle_automatic_updates(&mut self) {
        let enabled = !self.snapshot.updates.automatic_checks;
        if self.send_setting(&Request::SetAutomaticUpdateChecks { enabled }) {
            self.snapshot.updates.automatic_checks = enabled;
        }
    }

    fn toggle_agents_wait(&mut self) {
        let settings = Settings {
            agents_wait_for_jobs: !self.snapshot.settings.agents_wait_for_jobs,
        };
        if self.send_setting(&Request::SetSettings { settings }) {
            self.snapshot.settings = settings;
        }
    }

    /// Send a Configuration change; on failure, show why and report false.
    fn send_setting(&mut self, change: &Request) -> bool {
        match request(change) {
            Ok(Response::Ok) => return true,
            Ok(Response::Error { message }) => self.snapshot.error = Some(message),
            Err(error) => self.snapshot.error = Some(error.to_string()),
            _ => {}
        }
        false
    }
}

// ---- view -----------------------------------------------------------------

pub fn view(s: &Popover, cx: &mut Cx<Popover>) -> El {
    let theme = Theme::for_dark(cx.system_dark());
    let images = s.images.as_ref();
    let body = match &s.screen {
        Screen::List | Screen::Disk => col()
            .shrink()
            .min_h(0.0)
            .child(header(s, images))
            .children(notice(s, theme))
            .child(tabs(s, theme))
            .child(if s.screen == Screen::Disk {
                disk::view(s, theme, images).key("disk")
            } else {
                list(s, theme, images).key("running")
            }),
        Screen::Logs { name, text } => logs_view(s, name, text, theme),
        Screen::Configuration => configuration(s, theme),
        Screen::WhatsNew => whats_new_view(s, theme),
        Screen::Usage(measure) => usage(s, *measure, theme, images),
    };
    let root = col()
        .key("root")
        .w(WIDTH)
        .fill(theme.tint)
        .radius(12.0)
        .clip_rounded(12.0)
        .child(body);
    let root = match s.screen {
        // One height for both tabs, so switching keeps the window still.
        Screen::List | Screen::Disk => root.h(MAX_HEIGHT).child(el().grow(1.0)),
        // Fits its content, keeping the footer at the bottom of the shortest popover.
        Screen::Usage(_) => root
            .min_h(MIN_HEIGHT)
            .max_h(MAX_HEIGHT)
            .child(el().grow(1.0)),
        Screen::Logs { .. } => root.h(LOG_HEIGHT),
        Screen::Configuration => root.h(CONFIGURATION_HEIGHT),
        Screen::WhatsNew => root.h(WHATS_NEW_HEIGHT),
    };
    root.child(footer(s))
}

fn header(s: &Popover, images: Option<&ImageCache>) -> El {
    let theme = theme::dark();
    let live: Vec<&ProcessInfo> = s
        .snapshot
        .processes
        .iter()
        .filter(|p| p.status.is_alive())
        .collect();
    let rss: u64 = live
        .iter()
        .filter_map(|p| p.metrics)
        .map(|m| m.memory_bytes)
        .sum();
    let summary = if s.snapshot.loading {
        "Loading…".to_string()
    } else if live.is_empty() {
        "all quiet".to_string()
    } else {
        format!("{} running · {} RAM", live.len(), bytes(rss))
    };
    let mut daemon = el()
        .size(40.0, 40.0)
        .radius(6.0)
        .fill(theme.accent)
        .center();
    let mut wordmark = col().gap(4.0).grow(1.0).shrink();
    if let Some(images) = images {
        daemon = daemon.child(icons::tinted(
            images,
            icons::DAEMON,
            32.0,
            32.0,
            theme.on_accent,
        ));
        wordmark = wordmark.child(icons::tinted(
            images,
            icons::WORDMARK,
            70.0,
            19.0,
            theme.accent,
        ));
    }
    let wordmark = wordmark.child(
        text(summary)
            .font(mono(11.0, 400.0).lh(17.0))
            .color(theme.muted)
            .truncate(),
    );
    let mut header = row()
        .center_y()
        .gap(8.0)
        .px(16.0)
        .py(12.0)
        .fill(theme.tint)
        .border_sides([0.0, 0.0, 2.0, 0.0], theme.accent)
        .border_layout()
        .child(daemon)
        .child(wordmark);
    if let Some(variant) = pinch_client::installation::variant() {
        header = header.child(text(variant).font(font(11.0, 400.0)).color(theme.muted));
    }
    header.child(configuration_button(theme, images))
}

/// One line under the header: an available update, or else the notes that
/// came with the last one.
fn notice(s: &Popover, theme: Theme) -> Option<El> {
    let (message, action) = if let Some(version) = &s.snapshot.updates.available_version {
        (
            format!("Pinch {version} is available"),
            button("notice-update", "Update…", false, theme)
                .fill(theme.accent)
                .color(theme.on_accent)
                .on_press(|s: &mut Popover, tx: &mut Tx| s.check_for_updates(tx)),
        )
    } else if s.whats_new.unread {
        (
            format!("Updated to Pinch {}", env!("CARGO_PKG_VERSION")),
            button("notice-whats-new", "What's new", false, theme)
                .on_press(|s: &mut Popover| s.open_whats_new()),
        )
    } else {
        return None;
    };
    let mut actions = row().center_y().gap(4.0).child(action);
    if s.snapshot.updates.available_version.is_none() {
        actions = actions.child(
            icon_button(
                "notice-dismiss".into(),
                icons::X,
                "Dismiss",
                theme.text,
                theme,
            )
            .on_press(|s: &mut Popover| s.dismiss_whats_new()),
        );
    }
    Some(
        row()
            .key("notice")
            .center_y()
            .justify_between()
            .gap(8.0)
            .pl(16.0)
            .pr(12.0)
            .py(8.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
            .border_layout()
            .child(
                text(message)
                    .font(font(12.0, 500.0))
                    .color(theme.text)
                    .truncate()
                    .shrink(),
            )
            .child(actions),
    )
}

fn configuration_button(theme: Theme, images: Option<&ImageCache>) -> El {
    let mut button = el()
        .key("configuration")
        .role("button")
        .label("Configuration")
        .help("Configuration")
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(theme.hover)
        .on_press(|s: &mut Popover| s.set_screen(Screen::Configuration));
    if let Some(images) = images {
        button = button.child(icons::tinted(
            images,
            icons::SETTINGS,
            18.0,
            18.0,
            theme.muted,
        ));
    }
    button
}

/// A bordered box inset from the window's edges, for an offer or a group
/// of rows that belong together.
fn card(theme: Theme) -> El {
    col()
        .mx(12.0)
        .radius(8.0)
        .fill(theme.card)
        .border(1.0, theme.border)
        .border_layout()
}

/// One of a few mutually exclusive choices, drawn as a pill.
fn choice(key: &'static str, label: &'static str, active: bool, theme: Theme) -> El {
    let t = text(label)
        .key(key)
        .role("tab")
        .checked(active)
        .font(font(11.0, 500.0))
        .px(8.0)
        .py(2.0)
        .radius(6.0)
        .cursor(Cursor::Pointer);
    if active {
        t.fill(theme.accent).color(theme.on_accent)
    } else {
        t.color(theme.muted).hover_fill(theme.hover)
    }
}

/// Running and Disk, under the header.
fn tabs(s: &Popover, theme: Theme) -> El {
    row()
        .key("tabs")
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .center_y()
        .child(
            choice("tab-running", "Running", s.screen == Screen::List, theme)
                .on_press(|s: &mut Popover| s.set_screen(Screen::List)),
        )
        .child(
            choice("tab-disk", "Disk", s.screen == Screen::Disk, theme).on_press(
                |s: &mut Popover, tx: &mut Tx| {
                    if s.screen != Screen::Disk {
                        s.open_disk(tx)
                    }
                },
            ),
        )
}

fn onboarding_card(theme: Theme) -> El {
    let found = onboarding::detect();
    let names = found
        .iter()
        .map(|h| h.name)
        .collect::<Vec<_>>()
        .join(" and ");
    card(theme)
        .key("onboarding")
        .mt(12.0)
        .padding(12.0)
        .gap(8.0)
        .child(
            text("Your agents start things. Pinch keeps count.")
                .font(font(13.0, 600.0))
                .color(theme.text),
        )
        .child(
            text(format!(
                "Found {names}. Install the pinch skill so they start servers through pinch instead of launching duplicates."
            ))
            .font(font(12.0, 400.0))
            .color(theme.muted)
            .wrap(),
        )
        .child(
            row()
                .gap(8.0)
                .child(
                    button("onboard-install", "Install skill", false, theme)
                        .fill(theme.accent)
                        .color(theme.on_accent)
                        .on_press(|s: &mut Popover, tx: &mut Tx| s.finish_onboarding(true, tx)),
                )
                .child(
                    button("onboard-skip", "Not now", false, theme)
                        .on_press(|s: &mut Popover, tx: &mut Tx| s.finish_onboarding(false, tx)),
                ),
        )
}

fn list(s: &Popover, theme: Theme, images: Option<&ImageCache>) -> El {
    let list = ProcessList::new(&s.snapshot.processes, &s.snapshot.decisions);
    let mut body = col().key("list").pb(12.0);
    if s.snapshot.onboarding {
        body = body.child(onboarding_card(theme));
    }
    if s.snapshot.notifications == NotificationStatus::Disabled {
        body = body.child(
            col()
                .mx(12.0)
                .mb(8.0)
                .padding(12.0)
                .radius(8.0)
                .fill(theme.card)
                .gap(8.0)
                .child(
                    text("Notifications are off. Stale-process suggestions will appear here.")
                        .font(font(12.0, 400.0))
                        .color(theme.muted)
                        .wrap(),
                )
                .child(
                    button("notification-settings", "Notification settings", false, theme)
                        .on_press(|_: &mut Popover| {
                            let _ = std::process::Command::new("open")
                                .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
                                .spawn();
                        }),
                ),
        );
    }
    if let Some(error) = &s.snapshot.error {
        body = body.child(error_line(error, theme).px(16.0).py(8.0));
    }
    body = body.children(cause_section(s, theme, images));
    let servers = servers(s, &list, theme, images);
    if servers.is_empty() && s.snapshot.error.is_none() && !s.snapshot.loading {
        let mut empty = col().center().gap(4.0).py(32.0);
        if let Some(images) = images {
            empty = empty.child(icons::tinted(
                images,
                icons::DAEMON,
                48.0,
                48.0,
                theme.muted,
            ));
        }
        body = body.child(
            empty
                .child(
                    text("Nothing on the clock.")
                        .font(font(13.0, 500.0))
                        .color(theme.text),
                )
                .child(
                    text("Start a server through Pinch to track it here.")
                        .font(font(12.0, 400.0))
                        .color(theme.muted),
                ),
        );
    }
    body = body
        .children(servers)
        .children(apps(s, &list, theme, images));
    // Fills the window, scrolling when it outgrows the tallest popover.
    col()
        .shrink()
        .min_h(0.0)
        .child(body)
        .scroll(ScrollSpec::default())
}

fn servers(
    s: &Popover,
    list: &ProcessList<'_>,
    theme: Theme,
    images: Option<&ImageCache>,
) -> Vec<El> {
    let groups = list.managed_groups();
    let discovered = list.discovered();
    if groups.is_empty() && discovered.is_empty() {
        return Vec::new();
    }
    let decisions: Vec<Decision> = list.stale.iter().map(|(_, d)| (*d).clone()).collect();
    let mut header = section_label("SERVERS", theme).child(el().grow(1.0));
    if !decisions.is_empty() {
        let label = format!(
            "Stop {} stale · ~{}",
            decisions.len(),
            bytes(list.stale_ram())
        );
        let mut action = header_action("stop-stale", label, theme.danger, theme);
        if s.answering {
            action = action.opacity(0.5);
        } else {
            action = action
                .on_press(move |s: &mut Popover, tx: &mut Tx| s.stop_stale(decisions.clone(), tx));
        }
        header = header.child(action);
    }
    let mut out = vec![header];
    for (key, entries) in groups {
        out.push(agent_group_label(&key, theme, images));
        for (p, decision) in entries {
            out.push(server_row(s, p, decision, theme, images));
        }
    }
    if !discovered.is_empty() {
        let mut label = row().px(16.0).pt(12.0).pb(4.0).center_y().gap(8.0);
        if let Some(images) = images {
            label = label.child(icons::harness(images, None, theme.muted));
        }
        out.push(
            label.child(
                text("Started outside Pinch")
                    .font(font(11.0, 500.0))
                    .color(theme.muted),
            ),
        );
    }
    for p in discovered {
        out.push(server_row(s, p, None, theme, images));
    }
    out
}

/// A server on a port: one Pinch started, or one it discovered.
fn server_row(
    s: &Popover,
    p: &ProcessInfo,
    decision: Option<&Decision>,
    theme: Theme,
    images: Option<&ImageCache>,
) -> El {
    let managed = p.origin == Origin::Managed;
    let key = format!("server:{}", p.id.0);
    let mut subtitle = Vec::new();
    let (dot, subtitle_color) = if let Some(decision) = decision {
        subtitle.push(decision.quiet_since_ms.map_or_else(
            || "quiet".into(),
            |since| format!("quiet {}", duration(now_ms().saturating_sub(since))),
        ));
        (Dot::Filled(theme.stale), theme.stale)
    } else if managed {
        if p.job {
            subtitle.push("job".into());
        }
        subtitle.push(p.kind.label().to_string());
        subtitle.push(format!(
            "up {}",
            duration(now_ms().saturating_sub(p.started_at_ms))
        ));
        (Dot::Filled(theme.running), theme.faint)
    } else {
        subtitle.push(p.kind.label().to_string());
        if p.recognized {
            subtitle.push("✓ expected".into());
        }
        if let Some(repo) = p.repo.as_deref().and_then(|r| r.rsplit('/').next()) {
            subtitle.push(match &p.branch {
                Some(b) => format!("{repo}@{b}"),
                None => repo.to_string(),
            });
        }
        let color = if p.recognized {
            theme.faint
        } else {
            theme.muted
        };
        (Dot::Hollow(color), theme.faint)
    };
    subtitle.extend(p.ports.first().map(|port| format!(":{port}")));
    let (primary, secondary) = match p.metrics {
        Some(m) => (bytes(m.memory_bytes), format!("{:.0}% CPU", m.cpu_percent)),
        None => ("starting".into(), String::new()),
    };

    let mut actions = Vec::new();
    if !managed {
        let process = p.clone();
        let (label, glyph) = if p.recognized {
            ("Unrecognize this process", icons::UNDO)
        } else {
            ("Recognize until this process exits", icons::CHECK)
        };
        actions.push(
            icon_button(
                format!("recognize-{}", p.id.0),
                glyph,
                label,
                theme.text,
                theme,
            )
            .on_press(move |s: &mut Popover, tx: &mut Tx| {
                let process = Box::new(process.clone());
                let req = if process.recognized {
                    Request::Unrecognize { process }
                } else {
                    Request::Recognize { process }
                };
                s.send(req, tx);
            }),
        );
    }
    let target = p.id.0.clone();
    let confirm_key = key.clone();
    actions.push(
        icon_button(
            format!("stop-{}", p.id.0),
            icons::X,
            if managed { "Stop" } else { "Stop…" },
            theme.danger,
            theme,
        )
        .on_press(move |s: &mut Popover, tx: &mut Tx| {
            if managed {
                s.send(
                    Request::Stop {
                        name: target.clone(),
                    },
                    tx,
                );
            } else {
                s.confirm = Some(confirm_key.clone());
            }
        }),
    );

    let confirm = (s.confirm.as_deref() == Some(key.as_str())).then(|| {
        let process = p.clone();
        confirm_buttons(&key, "Stop", theme, move |s, tx| {
            s.send(
                Request::StopDiscovered {
                    process: Box::new(process.clone()),
                },
                tx,
            );
        })
    });

    let details = (!managed).then(|| process_details(p));
    let name = p.name.clone();
    let row = render_row(
        Row {
            key,
            dot,
            icon: images.map(|i| icons::runtime(i, &p.kind)),
            title: p.name.clone(),
            subtitle: subtitle.join(" · "),
            subtitle_color,
            details,
            primary,
            secondary,
            share: None,
            actions_visible: false,
        },
        actions,
        confirm,
        theme,
    );
    if managed {
        row.cursor(Cursor::Pointer)
            .on_press(move |s: &mut Popover| s.open_logs(name.clone()))
    } else {
        row
    }
}

fn apps(s: &Popover, list: &ProcessList<'_>, theme: Theme, images: Option<&ImageCache>) -> Vec<El> {
    let entries = app_entries(&s.snapshot, list);
    if entries.is_empty() {
        return Vec::new();
    }
    let header = section_label("APPS", theme).child(el().grow(1.0)).child(
        header_action("apps-all", "All apps ›".into(), theme.muted, theme)
            .on_press(|s: &mut Popover, tx: &mut Tx| s.open_usage(Measure::Memory, tx)),
    );
    let mut out = vec![header];
    for (index, (app, runs)) in entries.iter().enumerate() {
        out.push(app_row(
            s,
            "apps",
            index,
            app,
            Measure::Memory,
            None,
            runs.as_ref(),
            theme,
            images,
        ));
    }
    out
}

/// Leads the list while the Mac is struggling: what is causing it, each with
/// a way to stop it. The title says what is wrong in plain words.
fn cause_section(s: &Popover, theme: Theme, images: Option<&ImageCache>) -> Vec<El> {
    let (Some(strain), causes) = (s.snapshot.strain, causes(&s.snapshot)) else {
        return Vec::new();
    };
    if causes.is_empty() {
        return Vec::new();
    }
    let (title, color) = match (strain.cause, strain.critical) {
        (StrainCause::Memory, true) => ("YOUR MAC IS OUT OF MEMORY", theme.danger),
        (StrainCause::Memory, false) => ("YOUR MAC IS LOW ON MEMORY", theme.stale),
        (StrainCause::Cpu, _) => ("YOUR CPU IS MAXED OUT", theme.stale),
    };
    let header = row()
        .key("causes")
        .center_y()
        .px(16.0)
        .pt(12.0)
        .pb(4.0)
        .child(text(title).font(mono(10.0, 600.0)).color(color));
    let measure = strain_measure(strain);
    let mut out = vec![header];
    for (index, usage) in causes.into_iter().enumerate() {
        out.push(usage_row(
            s, "cause", index, usage, measure, None, theme, images,
        ));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn usage_row(
    s: &Popover,
    prefix: &'static str,
    index: usize,
    usage: Usage<'_>,
    measure: Measure,
    share: Option<f32>,
    theme: Theme,
    images: Option<&ImageCache>,
) -> El {
    match usage {
        Usage::App(app) => app_row(s, prefix, index, app, measure, share, None, theme, images),
        Usage::Workload(workload) => {
            workload_row(s, prefix, workload, measure, share, theme, images)
        }
    }
}

/// One command and what it started, whoever started it.
fn workload_row(
    s: &Popover,
    prefix: &'static str,
    workload: &Workload,
    measure: Measure,
    share: Option<f32>,
    theme: Theme,
    images: Option<&ImageCache>,
) -> El {
    // Rows re-sort every second; a pending Stop must stay on its workload.
    let key = format!("{prefix}-{}", workload.id);
    let (primary, secondary) = match measure {
        Measure::Cpu => (
            format!("{:.0}%", workload.cpu_percent),
            resources::bytes(workload.memory_bytes),
        ),
        Measure::Memory => (
            resources::bytes(workload.memory_bytes),
            format!("{:.0}% CPU", workload.cpu_percent),
        ),
    };
    let mut subtitle: Vec<String> = workload.started_by.iter().cloned().collect();
    subtitle.extend(workload.place());
    subtitle.push(match workload.process_count {
        1 => "1 process".to_string(),
        n => format!("{n} processes"),
    });
    let confirm_key = key.clone();
    let stop = icon_button(
        format!("{key}-stop"),
        icons::X,
        "Stop…",
        theme.danger,
        theme,
    )
    .on_press(move |s: &mut Popover| s.confirm = Some(confirm_key.clone()));
    let confirm = (s.confirm.as_deref() == Some(key.as_str())).then(|| {
        let id = workload.id.clone();
        confirm_buttons(&key, "Stop", theme, move |s, tx| {
            s.send(Request::StopWorkload { id: id.clone() }, tx)
        })
    });
    let kind = workload
        .command
        .first()
        .map_or(ProcessKind::Other(String::new()), |exe| {
            ProcessKind::from_exe(exe)
        });
    render_row(
        Row {
            key,
            dot: Dot::Filled(theme.running),
            icon: images.map(|i| icons::runtime(i, &kind)),
            title: workload.name.clone(),
            subtitle: subtitle.join(" · "),
            subtitle_color: theme.faint,
            details: Some(vec![
                workload.command.join(" "),
                format!("Directory: {}", workload.cwd),
            ]),
            primary,
            secondary,
            share,
            actions_visible: prefix == "cause",
        },
        vec![stop],
        confirm,
        theme,
    )
}

/// Cancel and a red confirm button, shown in place of a row's numbers.
fn confirm_buttons(
    key: &str,
    label: &'static str,
    theme: Theme,
    on_confirm: impl Fn(&mut Popover, &mut Tx) + 'static,
) -> El {
    row()
        .gap(4.0)
        .child(
            button(format!("{key}-cancel"), "Cancel", false, theme)
                .on_press(|s: &mut Popover| s.confirm = None),
        )
        .child(
            button(format!("{key}-confirm"), label, true, theme).on_press(
                move |s: &mut Popover, tx: &mut Tx| {
                    s.confirm = None;
                    on_confirm(s, tx);
                },
            ),
        )
}

fn back_button(key: &'static str, title: El, theme: Theme) -> El {
    row()
        .key(key)
        .role("button")
        .label("Back")
        .center_y()
        .gap(8.0)
        .px(8.0)
        .py(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(theme.hover)
        .on_press(|s: &mut Popover| s.back())
        .child(text("‹").font(font(16.0, 400.0)).color(theme.muted))
        .child(title)
}

fn logs_view(s: &Popover, name: &str, log: &str, theme: Theme) -> El {
    let process = s
        .snapshot
        .processes
        .iter()
        .rev()
        .find(|p| p.name == name && p.origin == Origin::Managed);
    let alive = process.is_some_and(|p| p.status.is_alive());
    let port = process
        .and_then(|p| p.ports.first())
        .map(|p| format!(":{p}"))
        .unwrap_or_default();

    let mut actions = row().gap(8.0);
    if alive {
        let stop_name = name.to_string();
        actions = actions.child(
            button("log-stop", "Stop", false, theme)
                .fill(theme.border)
                .on_press(move |s: &mut Popover, tx: &mut Tx| {
                    s.send(
                        Request::Stop {
                            name: stop_name.clone(),
                        },
                        tx,
                    )
                }),
        );
    }
    if let Some(process) = process.filter(|p| !p.status.is_alive()) {
        let target = process.id.0.clone();
        actions = actions.child(button("log-remove", "Remove", true, theme).on_press(
            move |s: &mut Popover, tx: &mut Tx| {
                s.send(
                    Request::Clear {
                        name: target.clone(),
                    },
                    tx,
                )
            },
        ));
    }
    let restart_name = name.to_string();
    actions = actions.child(button("log-restart", "Restart", false, theme).on_press(
        move |s: &mut Popover, tx: &mut Tx| {
            s.send(
                Request::Restart {
                    name: restart_name.clone(),
                },
                tx,
            )
        },
    ));

    let lines: Vec<El> = if log.trim().is_empty() {
        vec![
            text("No output yet.")
                .font(mono(10.5, 400.0).lh(15.0))
                .color(theme.faint),
        ]
    } else {
        log.lines()
            .enumerate()
            .map(|(i, l)| {
                text(strip_ansi(l))
                    .key(format!("log-{i}"))
                    .font(mono(10.5, 400.0).lh(15.0))
                    .color(theme.text)
            })
            .collect()
    };

    let title = row()
        .shrink()
        .center_y()
        .gap(8.0)
        .child(
            text(name.to_string())
                .font(font(14.0, 600.0))
                .color(theme.text)
                .truncate(),
        )
        .child(text(port).font(mono(12.0, 400.0)).color(theme.muted));
    let mut view = col().grow(1.0).shrink().min_h(0.0).child(
        row()
            .center_y()
            .justify_between()
            .gap(8.0)
            .px(12.0)
            .pt(12.0)
            .pb(8.0)
            .child(back_button("back", title, theme).grow(1.0).shrink())
            .child(actions),
    );
    if let Some(error) = &s.snapshot.error {
        view = view.child(error_line(error, theme).px(12.0).py(8.0));
    }
    view.child(
        col()
            .key("logs")
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .mx(12.0)
            .mb(8.0)
            .radius(6.0)
            .fill(theme.card)
            .border(1.0, theme.border)
            .border_layout()
            .child(col().padding(8.0).children(lines))
            // Lines don't wrap; follows new output while scrolled to the end.
            .scroll(ScrollSpec::stick_bottom())
            .scroll_xy(),
    )
}

fn configuration(s: &Popover, theme: Theme) -> El {
    let updates = &s.snapshot.updates;
    let check_updates = updates.enabled.then(|| {
        let check = button(
            "configuration-check-updates",
            "Check for Updates…",
            false,
            theme,
        );
        if updates.can_check || updates.available_version.is_some() {
            check.on_press(|s: &mut Popover, tx: &mut Tx| s.check_for_updates(tx))
        } else {
            check.opacity(0.4)
        }
    });
    let mut automatic_updates = toggle(
        "automatic-update-checks",
        "Automatic updates",
        updates.automatic_checks,
        theme,
    );
    automatic_updates = if updates.enabled {
        automatic_updates
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut Popover| s.toggle_automatic_updates())
    } else {
        automatic_updates.opacity(0.4)
    };
    let agents_wait = toggle(
        "agents-wait-for-jobs",
        "Let agents wait for each other's jobs",
        s.snapshot.settings.agents_wait_for_jobs,
        theme,
    )
    .focusable(true)
    .cursor(Cursor::Pointer)
    .on_press(|s: &mut Popover| s.toggle_agents_wait());

    let mut body = col()
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .child(settings_section("Updates", check_updates, theme).child(setting_row(
            "Automatic updates",
            if updates.enabled {
                "Check for new versions automatically. Installing an update always asks for approval."
            } else {
                "Updates are unavailable in this build."
            },
            automatic_updates,
            theme,
        ))
        .child(
            row()
                .center_y()
                .justify_between()
                .child(
                    text(format!("Version {}", env!("CARGO_PKG_VERSION")))
                        .font(font(12.0, 400.0))
                        .color(theme.faint),
                )
                .child(
                    button("configuration-whats-new", "What's new", false, theme)
                        .on_press(|s: &mut Popover| s.open_whats_new()),
                ),
        ))
        .child(settings_section("Agents", None, theme).child(setting_row(
            "Let agents wait for each other's jobs",
            "Agents may hold back a test run or build until other agents' jobs finish. Off, they start jobs right away.",
            agents_wait,
            theme,
        )));
    if let Some(error) = &s.snapshot.error {
        body = body.child(error_line(error, theme));
    }
    col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(
            row().px(12.0).pt(12.0).pb(8.0).child(
                back_button(
                    "configuration-back",
                    text("Configuration")
                        .font(font(14.0, 600.0))
                        .color(theme.text),
                    theme,
                )
                .grow(1.0),
            ),
        )
        .child(body)
}

/// Release notes for the versions installed since the user last looked.
fn whats_new_view(s: &Popover, theme: Theme) -> El {
    let mut body = col().px(16.0).pt(4.0).pb(16.0).gap(16.0);
    for release in &s.whats_new.releases {
        let mut section = col().gap(12.0).child(
            text(release.version.clone())
                .font(mono(11.0, 600.0))
                .color(theme.faint),
        );
        for note in &release.notes {
            let mut item = col().gap(2.0).child(
                styled(&note.title, theme)
                    .font(font(13.0, 600.0))
                    .color(theme.text),
            );
            if let Some(body) = &note.body {
                item = item.child(
                    styled(body, theme)
                        .font(font(12.0, 400.0))
                        .color(theme.muted),
                );
            }
            section = section.child(item);
        }
        body = body.child(section);
    }
    col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(
            row().px(12.0).pt(12.0).pb(8.0).child(
                back_button(
                    "whats-new-back",
                    text("What's new").font(font(14.0, 600.0)).color(theme.text),
                    theme,
                )
                .grow(1.0),
            ),
        )
        .child(
            col()
                .shrink()
                .min_h(0.0)
                .child(body)
                .scroll(ScrollSpec::default()),
        )
}

/// Changelog text with its bold and code spans, wrapped.
fn styled(t: &whats_new::Text, theme: Theme) -> El {
    let spans = t
        .bold
        .iter()
        .map(|r| Span::new(r.start, r.end).bold().color(theme.text))
        .chain(t.code.iter().map(|r| Span::new(r.start, r.end).mono()))
        .collect::<Vec<_>>();
    rich(t.text.clone(), spans)
}

/// A bordered group of settings with its title and an optional action.
fn settings_section(title: &'static str, action: Option<El>, theme: Theme) -> El {
    let mut header = row()
        .center_y()
        .justify_between()
        .min_h(24.0)
        .child(text(title).font(font(13.0, 600.0)).color(theme.text));
    if let Some(action) = action {
        header = header.child(action);
    }
    col()
        .gap(8.0)
        .padding(12.0)
        .radius(8.0)
        .border(1.0, theme.border)
        .border_layout()
        .child(header)
}

/// A label and its explanation on the left, the control on the right.
fn setting_row(label: &'static str, description: &'static str, control: El, theme: Theme) -> El {
    row()
        .gap(12.0)
        .justify_between()
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .child(text(label).font(font(13.0, 400.0)).color(theme.text))
                .child(
                    text(description)
                        .font(font(12.0, 400.0))
                        .color(theme.faint)
                        .wrap(),
                ),
        )
        .child(col().pt(1.0).child(control))
}

/// An on/off switch whose knob slides on a spring.
fn toggle(key: &'static str, label: &'static str, on: bool, theme: Theme) -> El {
    el().key(key)
        .role("switch")
        .label(label)
        .checked(on)
        .size(34.0, 20.0)
        .radius(10.0)
        .fill(if on { theme.accent } else { theme.border })
        .motion(rune::tok::motion::SNAPPY)
        .child(
            el().key(format!("{key}/knob"))
                .size(14.0, 14.0)
                .radius(7.0)
                .fill(theme.text)
                .absolute(if on { 17.0 } else { 3.0 }, 3.0),
        )
}

/// Whole-computer usage by app: what to look at when the meters are red.
fn usage(s: &Popover, measure: Measure, theme: Theme, images: Option<&ImageCache>) -> El {
    let system = &s.snapshot.system;
    let mut usages = usage_rows(&s.snapshot, measure);
    usages.truncate(USAGE_ROWS);
    let empty = usages.is_empty();
    let max = usages
        .first()
        .map_or(0.0, |u| u.value(measure))
        .max(f64::EPSILON);
    let summary = match measure {
        Measure::Cpu => system.cpu_percent.map_or_else(
            || "Measuring…".to_string(),
            |p| format!("{p:.0}% of total CPU capacity in use · 100% per app is one core"),
        ),
        Measure::Memory => {
            let mut parts = vec![format!(
                "{} of {} used",
                resources::bytes(system.memory_used_bytes),
                resources::bytes(system.memory_total_bytes)
            )];
            if system.swap_used_bytes > 0 {
                parts.push(format!("{} swap", resources::bytes(system.swap_used_bytes)));
            }
            parts.extend(resources::pressure_label(system.memory_pressure).map(str::to_owned));
            parts.join(" · ")
        }
    };
    let level = match measure {
        Measure::Cpu => resources::level_color(system.cpu_percent, None, theme),
        Measure::Memory => resources::level_color(
            resources::memory_percent(system),
            system.memory_pressure,
            theme,
        ),
    };
    let rows: Vec<El> = usages
        .into_iter()
        .enumerate()
        .map(|(index, usage)| {
            let share = (usage.value(measure) / max).clamp(0.0, 1.0) as f32;
            usage_row(
                s,
                "usage",
                index,
                usage,
                measure,
                Some(share),
                theme,
                images,
            )
        })
        .collect();

    let tab = |key: &'static str, label: &'static str, target: Measure| {
        let active = measure == target;
        let t = text(label)
            .key(key)
            .role("tab")
            .checked(active)
            .font(font(11.0, 500.0))
            .px(8.0)
            .py(2.0)
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut Popover, tx: &mut Tx| s.open_usage(target, tx));
        if active {
            t.fill(theme.accent).color(theme.on_accent)
        } else {
            t.color(theme.muted).hover_fill(theme.hover)
        }
    };

    let mut view = col()
        .shrink()
        .min_h(0.0)
        .child(
            row()
                .px(12.0)
                .pt(12.0)
                .pb(4.0)
                .center_y()
                .justify_between()
                .child(back_button(
                    "usage-back",
                    text("What's using it")
                        .font(font(14.0, 600.0))
                        .color(theme.text),
                    theme,
                ))
                .child(
                    row()
                        .gap(4.0)
                        .child(tab("usage-cpu", "CPU", Measure::Cpu))
                        .child(tab("usage-memory", "Memory", Measure::Memory)),
                ),
        )
        .child(
            row()
                .px(16.0)
                .pb(8.0)
                .center_y()
                .gap(8.0)
                .child(dot(level))
                .child(
                    text(summary)
                        .font(font(11.0, 400.0))
                        .color(theme.muted)
                        .truncate(),
                ),
        );
    if let Some(error) = &s.snapshot.error {
        view = view.child(error_line(error, theme).px(16.0).pb(8.0));
    }
    let mut list = col().key("usage-list").pb(8.0);
    if empty {
        list = list.child(
            text(
                if s.snapshot.apps.is_empty() && s.snapshot.workloads.is_empty() {
                    "Measuring…"
                } else {
                    "Nothing is using noticeable CPU."
                },
            )
            .font(font(12.0, 400.0))
            .color(theme.faint)
            .px(16.0)
            .py(12.0),
        );
    }
    view.child(
        col()
            .shrink()
            .min_h(0.0)
            .child(list.children(rows))
            .scroll(ScrollSpec::default()),
    )
}

/// One app in the usage screen or the main list's Apps section.
/// `share` draws a bar relative to the heaviest app shown.
#[allow(clippy::too_many_arguments)]
fn app_row(
    s: &Popover,
    prefix: &'static str,
    index: usize,
    app: &AppUsage,
    measure: Measure,
    share: Option<f32>,
    runs: Option<&AppServers>,
    theme: Theme,
    images: Option<&ImageCache>,
) -> El {
    // Rows re-sort every second; a pending Quit must stay on its app.
    let key = match app.close {
        Some(close) => format!("{prefix}-pid-{}", close.pid()),
        None => format!("{prefix}-{index}"),
    };
    let (primary, secondary) = match measure {
        Measure::Cpu => (
            format!("{:.0}%", app.cpu_percent),
            resources::bytes(app.memory_bytes),
        ),
        Measure::Memory => (
            resources::bytes(app.memory_bytes),
            format!("{:.0}% CPU", app.cpu_percent),
        ),
    };
    let automated = matches!(app.instance, Some(pinch_proto::Instance::Automated { .. }));
    let mut subtitle: Vec<String> = app.instance.iter().map(|i| i.label()).collect();
    subtitle.push(match app.process_count {
        1 => "1 process".to_string(),
        n => format!("{n} processes"),
    });
    if let Some(runs) = runs {
        let ports: Vec<String> = runs.ports.iter().map(|p| format!(":{p}")).collect();
        if !ports.is_empty() {
            subtitle.push(format!("runs {}", ports.join(" ")));
        }
    }
    let dot = if automated {
        Dot::Filled(theme.stale)
    } else if runs.is_some() && heavy_apps(std::slice::from_ref(app)).is_empty() {
        Dot::Filled(theme.faint)
    } else {
        Dot::Filled(theme.running)
    };
    let close_label = match app.close {
        Some(Close::Terminate { .. }) => "Close",
        _ => "Quit",
    };

    let mut actions = Vec::new();
    if app.close.is_some() {
        let confirm_key = key.clone();
        let tooltip = if automated {
            "Close the agent's browser…".to_string()
        } else {
            format!("Quit {}…", app.name)
        };
        actions.push(
            icon_button(
                format!("{key}-close"),
                icons::X,
                tooltip,
                theme.danger,
                theme,
            )
            .on_press(move |s: &mut Popover| s.confirm = Some(confirm_key.clone())),
        );
    }
    let confirm = (s.confirm.as_deref() == Some(key.as_str())).then(|| {
        let target = app.clone();
        confirm_buttons(&key, close_label, theme, move |s, tx| {
            s.close_app(&target, tx)
        })
    });
    render_row(
        Row {
            key,
            dot,
            icon: images.map(|i| icons::app(i, app.app_bundle.as_deref(), &app.name)),
            title: app.name.clone(),
            subtitle: subtitle.join(" · "),
            subtitle_color: if automated { theme.stale } else { theme.faint },
            details: None,
            primary,
            secondary,
            share,
            actions_visible: prefix == "cause",
        },
        actions,
        confirm,
        theme,
    )
}

fn footer(s: &Popover) -> El {
    let theme = theme::dark();
    let actions = row().center_y().gap(12.0).child(
        row()
            .key("quit")
            .role("button")
            .label("Quit pinch")
            .hover_group()
            .cursor(Cursor::Pointer)
            .on_press(|_: &mut Popover, tx: &mut Tx| {
                let _ = request(&Request::Shutdown);
                tx.quit();
            })
            .child(
                text("Quit pinch")
                    .font(font(11.0, 400.0))
                    .color(theme.faint)
                    .group_color(theme.text),
            ),
    );
    row()
        .key("footer")
        .fill(theme.tint)
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border)
        .border_layout()
        .center_y()
        .justify_between()
        .px(16.0)
        .py(8.0)
        .child(actions)
        .child(
            row()
                .center_y()
                .gap(12.0)
                .child(resources::disk_meter(&s.snapshot.disk, theme))
                .child(resources::indicators(&s.snapshot.system, theme)),
        )
}

// ---- small helpers --------------------------------------------------------

fn error_line(error: &str, theme: Theme) -> El {
    text(error.to_string())
        .font(font(12.0, 400.0))
        .color(theme.danger)
        .wrap()
}

fn dot(color: Color) -> El {
    el().size(8.0, 8.0).radius(4.0).fill(color)
}

/// Filled for something running as expected or needing attention; hollow
/// for a server Pinch did not start.
enum Dot {
    Filled(Color),
    Hollow(Color),
}

/// What every server and app row shows, in the same places.
struct Row {
    key: String,
    dot: Dot,
    icon: Option<El>,
    title: String,
    subtitle: String,
    subtitle_color: Color,
    /// Tooltip rows on the subtitle.
    details: Option<Vec<String>>,
    primary: String,
    secondary: String,
    share: Option<f32>,
    /// Show actions without hovering, where acting is the point.
    actions_visible: bool,
}

/// The shared row: dot, icon, name and subtitle, then the numbers, with
/// actions revealed on hover. `confirm` replaces actions and numbers.
fn render_row(row_spec: Row, actions: Vec<El>, confirm: Option<El>, theme: Theme) -> El {
    let dot = el().size(8.0, 8.0).radius(4.0);
    let dot = match row_spec.dot {
        Dot::Filled(color) => dot.fill(color),
        Dot::Hollow(color) => dot.border(1.0, color),
    };
    let numbers = col()
        .w(64.0)
        .items_end()
        .child(
            text(row_spec.primary)
                .font(mono(12.0, 400.0))
                .color(theme.text),
        )
        .child(
            text(row_spec.secondary)
                .font(mono(10.5, 400.0))
                .color(theme.faint),
        );
    let right = confirm.unwrap_or_else(|| {
        let mut right = row().center_y().gap(8.0);
        if !actions.is_empty() {
            let actions = row().gap(4.0).children(actions);
            right = right.child(if row_spec.actions_visible {
                actions
            } else {
                actions.group_opacity(0.0, 1.0)
            });
        }
        right.child(numbers)
    });
    let mut subtitle = text(row_spec.subtitle)
        .key(format!("{}-subtitle", row_spec.key))
        .font(font(11.0, 400.0))
        .color(row_spec.subtitle_color)
        .truncate();
    if let Some(details) = row_spec.details {
        let mut lines = details.into_iter();
        if let Some(first) = lines.next() {
            subtitle = subtitle.help(first);
        }
        for line in lines {
            subtitle = subtitle.help_row(line);
        }
    }
    let mut main = row().center_y().gap(12.0).child(dot);
    if let Some(icon) = row_spec.icon {
        main = main.child(icon);
    } else {
        main = main.child(el().size(20.0, 20.0));
    }
    let main = main
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(2.0)
                .child(
                    text(row_spec.title)
                        .font(font(13.0, 500.0))
                        .color(theme.text)
                        .truncate(),
                )
                .child(subtitle),
        )
        .child(right);
    let mut out = col()
        .key(row_spec.key)
        .hover_group()
        .mx(8.0)
        .px(8.0)
        .py(6.0)
        .radius(6.0)
        .gap(4.0)
        .hover_fill(theme.hover)
        .child(main);
    // Full row width, so bars compare across rows.
    if let Some(share) = row_spec.share {
        out = out.child(
            row()
                .h(3.0)
                .w_full()
                .radius(1.5)
                .fill(theme.border)
                .child(el().h_full().w_frac(share).radius(1.5).fill(theme.muted)),
        );
    }
    out
}

fn header_action(key: &'static str, label: String, color: Color, theme: Theme) -> El {
    text(label)
        .key(key)
        .role("button")
        .px(8.0)
        .radius(6.0)
        .font(font(11.0, 400.0))
        .color(color)
        .cursor(Cursor::Pointer)
        .hover_fill(theme.hover)
}

/// Where a discovered server came from, before stopping it.
fn process_details(p: &ProcessInfo) -> Vec<String> {
    let unknown = |v: Option<&str>| v.unwrap_or("Unknown").to_string();
    vec![
        "Started outside Pinch".into(),
        "Stop sends SIGTERM to this PID only; it may restart or lose unsaved work.".into(),
        format!("PID {}", p.pid.unwrap_or_default()),
        format!("App: {}", unknown(p.app_bundle.as_deref())),
        format!("Launched via: {}", unknown(p.launcher_app.as_deref())),
        format!("Executable: {}", unknown(p.executable.as_deref())),
        format!("Command: {}", p.command.join(" ")),
        format!("Directory: {}", p.cwd),
    ]
}

fn agent_group_label(group: &ProcessGroup, theme: Theme, images: Option<&ImageCache>) -> El {
    let workspace = std::path::Path::new(&group.workspace)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| group.workspace.clone());
    let mut header = row()
        .key(format!("group:{}", group.label()))
        .px(16.0)
        .pt(12.0)
        .pb(4.0)
        .center_y()
        .gap(8.0);
    if let Some(images) = images {
        header = header.child(icons::harness(
            images,
            group.agent.as_ref().map(|a| a.harness),
            theme.muted,
        ));
    }
    header = header.child(
        text(workspace)
            .font(font(11.0, 500.0))
            .color(theme.muted)
            .truncate(),
    );
    if let Some(thread) = group.agent.as_ref().and_then(|a| a.thread_id.as_ref()) {
        let short = if thread.chars().count() > 20 {
            format!("{}…", thread.chars().take(8).collect::<String>())
        } else {
            thread.clone()
        };
        header = header
            .child(text("/").font(font(11.0, 400.0)).color(theme.faint))
            .child(
                text(short)
                    .font(font(11.0, 400.0))
                    .color(theme.muted)
                    .truncate(),
            );
    }
    let mut lines = vec![group.workspace.clone()];
    if let Some(branch) = &group.branch {
        lines.push(format!("Branch: {branch}"));
    }
    if let Some(agent) = &group.agent {
        if let Some(thread) = &agent.thread_id {
            lines.push(format!("Thread: {thread}"));
        }
        if let Some(id) = &agent.agent_id {
            lines.push(format!("Agent: {id}"));
        }
    }
    let mut header = header.help(
        group
            .agent
            .as_ref()
            .map_or("Unattributed", |a| a.harness.label()),
    );
    for line in lines {
        header = header.help_row(line);
    }
    header
}

fn section_label(label: impl Into<String>, theme: Theme) -> El {
    row().center_y().px(16.0).pt(12.0).pb(4.0).child(
        text(label.into())
            .font(mono(10.0, 600.0))
            .color(theme.faint),
    )
}

fn icon_button(
    key: String,
    glyph: &'static str,
    tooltip: impl Into<String>,
    hover: Color,
    theme: Theme,
) -> El {
    let tooltip = tooltip.into();
    el().key(key)
        .role("button")
        .label(tooltip.clone())
        .help(tooltip)
        .hover_group()
        .size(22.0, 22.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(theme.hover)
        .child(
            icons::glyph(glyph, 14.0)
                .color(theme.muted)
                .group_color(hover),
        )
}

fn button(key: impl Into<String>, label: &'static str, danger: bool, theme: Theme) -> El {
    let (bg, fg) = if danger {
        (theme.danger, theme.on_danger)
    } else {
        (theme.hover, theme.text)
    };
    text(label)
        .key(key.into())
        .role("button")
        .px(12.0)
        .py(4.0)
        .radius(6.0)
        .fill(bg)
        .color(fg)
        .font(font(12.0, 500.0))
        .cursor(Cursor::Pointer)
        .hover_brightness(0.9)
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn bytes(n: u64) -> String {
    resources::bytes(n)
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

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    /// Requests from these tests go to an empty home, never the real engine.
    fn isolate() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let home = std::env::temp_dir().join(format!("pinch-ui-test-{}", std::process::id()));
            // SAFETY: set once, before any test thread reads the environment here.
            unsafe { std::env::set_var("PINCH_HOME", home) };
        });
    }

    fn process(name: &str) -> ProcessInfo {
        ProcessInfo {
            agent: None,
            id: pinch_proto::ProcessId(name.into()),
            name: name.into(),
            kind: pinch_proto::ProcessKind::Node,
            origin: Origin::Managed,
            recognized: false,
            status: pinch_proto::Status::Running,
            command: vec![],
            cwd: "/work".into(),
            executable: None,
            app_bundle: None,
            launcher_app: None,
            app: None,
            repo: None,
            project: None,
            branch: None,
            owner: None,
            pid: None,
            ports: vec![3000],
            started_at_ms: 0,
            last_output_ms: None,
            log_path: None,
            metrics: None,
            job: false,
            peak: None,
            ended_at_ms: None,
        }
    }

    fn runtime(snapshot: Snapshot) -> Runtime<Popover> {
        isolate();
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = Runtime::new(Popover::new(Mode::Dev, snapshot), view, (400.0, 700.0), env);
        rt.frame(0.0);
        rt
    }

    fn tap(rt: &mut Runtime<Popover>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
    }

    /// Requests that reached the stand-in engine, as JSON lines.
    static RECEIVED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    /// Answer requests in the isolated home like an engine would, recording
    /// each one, so a test can check what a button sent.
    fn stand_in_engine() {
        use std::io::{BufRead, BufReader, Write};
        isolate();
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let path = pinch_client::socket_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let _ = std::fs::remove_file(&path);
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut line = String::new();
                    let mut reader = BufReader::new(&stream);
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let reply = if line.contains(r#""type":"snapshot""#) {
                        r#"{"type":"snapshot","processes":[],"decisions":[]}"#
                    } else {
                        r#"{"type":"ok"}"#
                    };
                    RECEIVED.lock().unwrap().push(line.trim().to_string());
                    let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
                }
            });
        });
    }

    fn workload(id: &str, name: &str, gib: u64) -> Workload {
        Workload {
            id: id.into(),
            name: name.into(),
            command: vec!["pnpm".into(), "test:e2e".into()],
            cwd: "/work".into(),
            repo: None,
            project: None,
            branch: None,
            started_by: Some("Claude Code".into()),
            process: None,
            process_count: 3,
            cpu_percent: 100.0,
            memory_bytes: gib << 30,
            started_at_ms: 0,
        }
    }

    fn strained(workloads: Vec<Workload>) -> Snapshot {
        Snapshot {
            workloads,
            strain: Some(Strain {
                since_ms: 0,
                cause: StrainCause::Memory,
                critical: true,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn stop_stays_on_its_workload_when_the_list_resorts() {
        stand_in_engine();
        let mut rt = runtime(strained(vec![
            workload("w:1:1", "e2e", 3),
            workload("w:2:2", "build", 2),
        ]));
        tap(&mut rt, "cause-w:1:1-stop");
        // The next sample makes the other workload heavier.
        rt.state.apply(
            strained(vec![
                workload("w:2:2", "build", 4),
                workload("w:1:1", "e2e", 3),
            ]),
            None,
        );
        rt.frame(0.1);
        tap(&mut rt, "cause-w:1:1-confirm");
        let received = RECEIVED.lock().unwrap();
        assert!(
            received
                .iter()
                .any(|r| r == r#"{"type":"stop_workload","id":"w:1:1"}"#),
            "Stop sent {received:?}"
        );
        assert!(!received.iter().any(|r| r.contains("w:2:2")));
    }

    #[test]
    fn the_list_leads_with_causes_only_while_strained() {
        let rt = runtime(strained(vec![workload("w:1:1", "e2e", 3)]));
        assert!(rt.find("causes").is_some());
        assert!(rt.find("cause-w:1:1-stop").is_some());
        let mut calm = strained(vec![workload("w:1:1", "e2e", 3)]);
        calm.strain = None;
        let rt = runtime(calm);
        assert!(rt.find("causes").is_none());
    }

    #[test]
    fn the_cog_opens_configuration_and_back_returns_to_the_list() {
        let mut rt = runtime(Snapshot::default());
        tap(&mut rt, "configuration");
        assert_eq!(rt.state.screen, Screen::Configuration);
        tap(&mut rt, "configuration-back");
        assert_eq!(rt.state.screen, Screen::List);
    }

    #[test]
    fn running_and_disk_are_tabs_and_the_disk_meter_opens_disk() {
        let mut rt = runtime(Snapshot::default());
        tap(&mut rt, "tab-disk");
        assert_eq!(rt.state.screen, Screen::Disk);
        tap(&mut rt, "tab-running");
        assert_eq!(rt.state.screen, Screen::List);
        tap(&mut rt, "meter-disk");
        assert_eq!(rt.state.screen, Screen::Disk);
    }

    #[test]
    fn a_row_being_deleted_is_hidden_until_the_engine_answers() {
        let mut rt = runtime(Snapshot::default());
        let leftover = |path: &str| pinch_proto::Leftover {
            id: path.into(),
            kind: pinch_proto::LeftoverKind::Worktree,
            tool: None,
            path: path.into(),
            project: None,
            branch: None,
            freeable_bytes: Some(1),
            modified_ms: None,
            deletable: true,
            reasons: vec![],
        };
        let report = DiskReport {
            leftovers: vec![leftover("a"), leftover("b")],
            ..Default::default()
        };
        rt.state.set_screen(Screen::Disk);
        rt.state.disk = Some(report.clone());
        rt.state.deleting.insert("a".into());
        rt.invalidate();
        rt.frame(0.1);
        assert!(rt.find("delete-a").is_none());
        assert!(rt.find("delete-b").is_some());

        // The poller still reports it while the engine checks it.
        rt.state.disk = Some(report);
        rt.invalidate();
        rt.frame(0.1);
        assert!(rt.find("delete-a").is_none());

        // Refused: it shows again.
        rt.state.deleting.clear();
        rt.invalidate();
        rt.frame(0.1);
        assert!(rt.find("delete-a").is_some());
    }

    #[test]
    fn configuration_returns_to_the_tab_it_opened_from() {
        let mut rt = runtime(Snapshot::default());
        tap(&mut rt, "tab-disk");
        tap(&mut rt, "configuration");
        assert_eq!(rt.state.screen, Screen::Configuration);
        tap(&mut rt, "configuration-back");
        assert_eq!(rt.state.screen, Screen::Disk);
    }

    #[test]
    fn whats_new_opens_from_configuration_and_returns_to_the_list() {
        let mut rt = runtime(Snapshot::default());
        tap(&mut rt, "configuration");
        tap(&mut rt, "configuration-whats-new");
        assert_eq!(rt.state.screen, Screen::WhatsNew);
        tap(&mut rt, "whats-new-back");
        assert_eq!(rt.state.screen, Screen::List);
    }

    #[test]
    fn the_notice_offers_unread_notes_until_they_are_opened() {
        isolate();
        let mut popover = Popover::new(Mode::Dev, Snapshot::default());
        popover.whats_new.unread = true;
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = Runtime::new(popover, view, (400.0, 700.0), env);
        rt.frame(0.0);
        tap(&mut rt, "notice-whats-new");
        assert_eq!(rt.state.screen, Screen::WhatsNew);
        assert!(!rt.state.whats_new.unread);
        tap(&mut rt, "whats-new-back");
        assert!(rt.find("notice").is_none());
    }

    #[test]
    fn an_available_update_takes_the_notice_from_unread_notes() {
        isolate();
        let mut snapshot = Snapshot::default();
        snapshot.updates.available_version = Some("9.0.0".into());
        let mut popover = Popover::new(Mode::Dev, snapshot);
        popover.whats_new.unread = true;
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = Runtime::new(popover, view, (400.0, 700.0), env);
        rt.frame(0.0);
        assert!(rt.find("notice-update").is_some());
        assert!(rt.find("notice-whats-new").is_none());
    }

    #[test]
    fn the_meters_open_usage_for_their_resource() {
        let mut rt = runtime(Snapshot::default());
        tap(&mut rt, "meter-CPU");
        assert_eq!(rt.state.screen, Screen::Usage(Measure::Cpu));
        tap(&mut rt, "usage-memory");
        assert_eq!(rt.state.screen, Screen::Usage(Measure::Memory));
    }

    #[test]
    fn stopping_a_managed_server_does_not_open_its_logs() {
        let mut rt = runtime(Snapshot {
            processes: vec![process("web")],
            ..Default::default()
        });
        tap(&mut rt, "stop-web");
        assert_eq!(rt.state.screen, Screen::List);
        let mut rt = runtime(Snapshot {
            processes: vec![process("web")],
            ..Default::default()
        });
        tap(&mut rt, "server:web");
        assert!(matches!(rt.state.screen, Screen::Logs { .. }));
    }

    #[test]
    fn logs_open_at_the_end_and_long_lines_scroll_sideways() {
        isolate();
        let mut log: Vec<String> = (0..300).map(|i| format!("line {i}")).collect();
        log[299] = format!("end {}", "x".repeat(400));
        let mut state = Popover::new(
            Mode::Dev,
            Snapshot {
                processes: vec![process("web")],
                ..Default::default()
            },
        );
        state.set_screen(Screen::Logs {
            name: "web".into(),
            text: log.join("\n"),
        });
        let env = Env {
            system_dark: false,
            scale: 2.0,
        };
        let mut rt = Runtime::new(state, view, (400.0, 700.0), env);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let viewport = rt.presented("logs").unwrap().0;
        let last = rt.presented("log-299").unwrap().0;
        assert!(
            last[1] + last[3] <= viewport[1] + viewport[3] + 1.0 && last[1] >= viewport[1],
            "the last line is in view: {last:?} in {viewport:?}"
        );
        assert!(
            last[2] > viewport[2],
            "long lines keep their width: {last:?}"
        );
    }
}
