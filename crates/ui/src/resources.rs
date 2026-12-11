//! Compact views of the engine's cached whole-computer metrics.

use pinch_proto::{AppUsage, Close, DiskSummary, MemoryPressure, SystemMetrics};
use rune::{Color, Cursor, El, el, row, text};

use crate::theme::Theme;
use crate::view::{Popover, font};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Measure {
    Cpu,
    Memory,
}

/// The footer meters; clicking one opens what is using that resource.
pub fn indicators(usage: &SystemMetrics, theme: Theme) -> El {
    row()
        .center_y()
        .gap(12.0)
        .child(meter(
            "CPU",
            Measure::Cpu,
            usage.cpu_percent,
            None,
            cpu_details(usage),
            theme,
        ))
        .child(meter(
            "RAM",
            Measure::Memory,
            memory_percent(usage),
            usage.memory_pressure,
            memory_details(usage),
            theme,
        ))
}

/// What agents left on disk that Pinch can delete; opens the Disk tab.
pub fn disk_meter(disk: &DiskSummary, theme: Theme) -> El {
    let (value, color, line) = match disk.scanned_at_ms {
        None => ("–".to_string(), theme.faint, "Not scanned yet".to_string()),
        Some(_) if disk.deletable_count == 0 => (
            "0".to_string(),
            theme.faint,
            "Nothing agents left behind is safe to delete".to_string(),
        ),
        Some(_) => (
            bytes(disk.deletable_bytes),
            theme.muted,
            format!(
                "{} safe to delete in {} items agents left behind",
                bytes(disk.deletable_bytes),
                disk.deletable_count
            ),
        ),
    };
    row()
        .key("meter-disk")
        .role("button")
        .label("Agent leftovers on disk")
        .center_y()
        .gap(4.0)
        .padding(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(theme.hover)
        .on_press(|s: &mut Popover, tx: &mut rune::Tx| s.open_disk(tx))
        .child(text("DISK").font(font(9.0, 400.0)).color(theme.muted))
        .child(text(value).font(font(9.0, 500.0)).color(color))
        .help("Agent leftovers")
        .help_row(line)
        .help_row("Worktrees, scratch folders and containers · click to review")
}

pub fn memory_percent(usage: &SystemMetrics) -> Option<f32> {
    (usage.memory_total_bytes > 0)
        .then(|| usage.memory_used_bytes as f32 / usage.memory_total_bytes as f32 * 100.0)
}

/// Meter color. macOS fills memory with caches on purpose, so when the kernel
/// reports pressure, that decides the RAM color rather than "used".
pub fn level_color(percent: Option<f32>, pressure: Option<MemoryPressure>, theme: Theme) -> Color {
    match (pressure, percent) {
        (Some(MemoryPressure::Critical), _) => theme.danger,
        (Some(MemoryPressure::Warning), _) => theme.stale,
        (Some(MemoryPressure::Normal), _) => theme.running,
        (None, Some(p)) if p >= 85.0 => theme.danger,
        (None, Some(p)) if p >= 60.0 => theme.stale,
        _ => theme.running,
    }
}

pub fn pressure_label(pressure: Option<MemoryPressure>) -> Option<&'static str> {
    pressure.map(|p| match p {
        MemoryPressure::Normal => "Memory pressure normal",
        MemoryPressure::Warning => "Memory pressure high",
        MemoryPressure::Critical => "Memory pressure critical",
    })
}

/// Ask an app to quit the normal way, as the Dock's Quit does, so it can save
/// work or refuse. Checks that the PID still belongs to the same app.
pub fn quit(app: &AppUsage) -> Result<(), String> {
    use objc2_app_kit::NSRunningApplication;
    let (Some(Close::Quit { pid }), Some(bundle)) = (app.close, app.app_bundle.as_deref()) else {
        return Err(format!("{} can't be quit from Pinch", app.name));
    };
    let running = i32::try_from(pid)
        .ok()
        .and_then(NSRunningApplication::runningApplicationWithProcessIdentifier)
        .filter(|running| {
            running
                .bundleURL()
                .and_then(|url| url.path())
                .is_some_and(|path| path.to_string() == bundle)
        })
        .ok_or_else(|| format!("{} is no longer running", app.name))?;
    if running.terminate() {
        Ok(())
    } else {
        Err(format!("{} did not accept the request to quit", app.name))
    }
}

fn cpu_details(usage: &SystemMetrics) -> Vec<String> {
    vec![usage.cpu_percent.map_or_else(
        || "Measuring…".into(),
        |p| format!("{p:.0}% of total CPU capacity in use"),
    )]
}

fn memory_details(usage: &SystemMetrics) -> Vec<String> {
    if usage.memory_total_bytes == 0 {
        return vec!["Measuring…".into()];
    }
    let mut lines = vec![
        format!(
            "{:.0}% used · {} of {}",
            usage.memory_used_bytes as f64 / usage.memory_total_bytes as f64 * 100.0,
            bytes(usage.memory_used_bytes),
            bytes(usage.memory_total_bytes)
        ),
        format!(
            "{} available · {} swap used",
            bytes(usage.memory_available_bytes),
            bytes(usage.swap_used_bytes)
        ),
    ];
    lines.extend(pressure_label(usage.memory_pressure).map(str::to_owned));
    lines
}

fn meter(
    label: &'static str,
    measure: Measure,
    percent: Option<f32>,
    pressure: Option<MemoryPressure>,
    details: Vec<String>,
    theme: Theme,
) -> El {
    let fill = level_color(percent, pressure, theme);
    let filled = percent.map(|p| (p.clamp(0.0, 100.0) / 100.0 * 8.0).ceil() as usize);
    let mut e = row()
        .key(format!("meter-{label}"))
        .role("button")
        .label(format!("System {label}"))
        .center_y()
        .gap(4.0)
        .padding(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(theme.hover)
        .on_press(move |s: &mut Popover, tx: &mut rune::Tx| s.open_usage(measure, tx))
        .child(text(label).font(font(9.0, 400.0)).color(theme.muted))
        .child(row().gap(2.0).children((0..8).map(|index| {
            el().size(3.0, 9.0)
                .radius(1.0)
                .fill(if filled.is_some_and(|n| index < n) {
                    fill
                } else {
                    theme.border
                })
        })))
        .help(format!("System {label}"));
    for line in details {
        e = e.help_row(line);
    }
    e.help_row("Whole computer · click to see what's using it")
}

pub fn bytes(n: u64) -> String {
    if n >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{:.0} MiB", n as f64 / (1024.0 * 1024.0))
    }
}
