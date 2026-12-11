//! `pinch-ui`: the Rune desktop app, prewarmed by the engine.
//! The runtime stays ready between menu bar clicks.
//! See DEVELOPMENT.md.

mod icons;
mod process_list;
mod resources;
mod theme;
mod view;
mod whats_new;

use std::time::Duration;

use rune::{
    Align, App, AppHandle, AppSpec, DisplayTarget, ImageCache, Key, KeyEvent, OverlayPlacement,
    ScreenEdge, Tx, WindowOptions,
};
use view::{Mode, Popover};

/// `x,y`: where the menu bar icon is (centre x, bottom y), in points from the
/// top-left of the screen.
fn parse_point(value: &str) -> Option<(f32, f32)> {
    let (x, y) = value.split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

fn main() {
    // Start Metal device and shader setup on its own thread while the first
    // snapshot is fetched.
    rune::prewarm_gpu();
    let args: Vec<String> = std::env::args().collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let mode = if flag("--resident") {
        Mode::Resident
    } else if flag("--dev") {
        Mode::Dev
    } else {
        Mode::Standalone
    };
    let anchor = args
        .iter()
        .skip_while(|a| *a != "--anchor")
        .nth(1)
        .and_then(|v| parse_point(v));

    // The resident panel starts empty and fills from its first poll; others
    // open with data.
    let initial = if mode == Mode::Resident {
        view::Snapshot {
            loading: true,
            ..Default::default()
        }
    } else {
        view::fetch(mode)
    };

    let spec = AppSpec::<Popover> {
        setup: Some(|s, waker| s.images = Some(ImageCache::new(waker))),
        on_key: Some(on_key),
        // San Francisco, as AppKit uses, and Menlo for numbers and logs.
        families: ("System Font", "Menlo"),
        ..AppSpec::new("Pinch", (view::WIDTH, 400.0), || unreachable!(), view::view)
    };
    let options = match mode {
        // A non-activating panel takes keyboard focus without making
        // pinch-ui the active app, so opening never depends on macOS agreeing
        // to hand activation over from pinchd.
        Mode::Resident => WindowOptions::launcher_panel(),
        Mode::Dev | Mode::Standalone => WindowOptions::default()
            .borderless(true)
            .transparent(true)
            .resizable(false),
    }
    .min_size((0.0, 0.0))
    .macos(|m| m.shadow(true).corner_radius(12.0));

    let app = App::new(spec)
        .window_options(options)
        .fit_content_height()
        .on_focus(on_focus);
    // Accessory: no Dock icon or Command-Tab entry, and launching doesn't
    // activate the app, so Stage Manager leaves the user's windows alone.
    let app = if mode == Mode::Resident {
        app.accessory().windowless()
    } else {
        app
    };
    let handle = app.handle();
    let state_handle = handle.clone();
    let app = app.init(move || {
        let mut popover = Popover::new(mode, initial);
        popover.handle = Some(state_handle);
        popover.whats_new = whats_new::load();
        popover
    });

    poll(handle.clone(), mode);
    if mode == Mode::Resident {
        listen(handle.clone());
    } else if let Some(anchor) = anchor {
        place(&handle, anchor);
    }
    app.run();
}

/// The engine samples system metrics even while the popover is closed. Poll
/// its cached snapshot and the open log once a second.
fn poll(handle: AppHandle<Popover>, mode: Mode) {
    std::thread::spawn(move || {
        let logs_for = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let disk_open = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = logs_for.clone();
        let shared_disk = disk_open.clone();
        handle.update(move |s, _| {
            s.logs_for = shared;
            s.disk_open = shared_disk;
        });
        loop {
            let name = logs_for.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let snapshot = view::fetch(mode);
            let logs = name.and_then(|name| view::fetch_logs(&name));
            let disk = disk_open
                .load(std::sync::atomic::Ordering::Relaxed)
                .then(view::fetch_disk)
                .flatten();
            let panel = handle.clone();
            // A hidden panel takes the data without re-rendering; showing it
            // commits a frame anyway.
            handle.update_if(move |s, _| {
                s.apply(snapshot, logs);
                if disk.is_some() {
                    s.disk = disk;
                }
                mode != Mode::Resident || panel.is_visible()
            });
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

/// `toggle` comes from the menu bar icon, `show` from notifications and first
/// launch; either may carry `x,y`. Closing stdin quits.
fn listen(handle: AppHandle<Popover>) {
    std::thread::spawn(move || {
        use std::io::BufRead as _;
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let (verb, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            let show_only = verb == "show";
            let anchor = parse_point(rest);
            let panel = handle.clone();
            handle.update(move |s, tx| {
                if panel.is_visible() {
                    // Close only a popover the user is using; otherwise
                    // bring it forward again.
                    if s.focused && !show_only {
                        panel.hide();
                        return;
                    }
                } else if !show_only && s.recently_closed() {
                    // The click that blurred and closed it: stay closed.
                    return;
                }
                s.reopen();
                match anchor {
                    Some(anchor) => place(&panel, anchor),
                    None => tx.center_window(),
                }
                panel.show();
            });
        }
        handle.quit();
    });
}

/// Under the menu bar icon, kept 8 points inside the screen.
fn place(handle: &AppHandle<Popover>, (x, y): (f32, f32)) {
    let left = (x - view::WIDTH / 2.0).clamp(8.0, screen_width() - view::WIDTH - 8.0);
    handle.place(
        DisplayTarget::Primary,
        OverlayPlacement::Edge {
            edge: ScreenEdge::Top,
            margin: y + 6.0,
            align: Align::Start,
            inset: left,
        },
    );
}

fn screen_width() -> f32 {
    objc2_foundation::MainThreadMarker::new()
        .and_then(|mtm| objc2_app_kit::NSScreen::screens(mtm).firstObject())
        .map_or(1440.0, |s| s.frame().size.width as f32)
}

/// Close on blur, except when the development preview is beside an editor.
fn on_focus(s: &mut Popover, focused: bool, tx: &mut Tx) {
    let was_focused = s.focused;
    s.focused = focused;
    if !focused && was_focused && s.mode != Mode::Dev {
        s.dismiss(tx);
    }
}

fn on_key(s: &mut Popover, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.key == Key::Escape {
        s.escape(tx);
        return true;
    }
    false
}
