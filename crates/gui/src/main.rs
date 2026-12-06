//! # UDM: Universal Download Manager desktop app
//!
//! A native Rust/Slint front-end for the Usagi (`usagi`) download engine,
//! targeting Windows 11. The desktop app presents task/detail views,
//! category options, EN/VI strings, Dark/Light/Auto appearance, tray totals
//! and an active-downloads popup. The engine performs the transfers.
//!
//! Closing hides to the tray by default; minimize-to-tray, start-minimized
//! and start-with-Windows are separate opt-ins. Startup uses a disclosed
//! per-user HKCU Run entry. The optional browser-handoff coordinator serves
//! registered local callers and exposes pending associations as read-only
//! Needs recovery rows, distinct from engine tasks. A prepared handoff
//! opens its own confirmation window.
//!
//! No telemetry, administrator rights or services are required or
//! implemented. Startup removes the previous update's `.old` backups
//! before the engine and the window start. Update checks are on by
//! default and run at startup and every 6 hours while the app runs, as
//! well as from the manual Check for Updates button; a durable opt-out
//! turns them off. An explicit Apply downloads the new build, verifies
//! it, swaps it in and relaunches into it - apply is never automatic.
//! Application data
//! is per-user, or in `data/` beside the
//! executable in portable mode; downloads have their own destination.
//! Panic diagnostics stay in the local log. See `docs/PRIVACY.md` and
//! `docs/OPERATIONS.md` in the repository. `UDM-cli` is the standalone
//! headless front-end, not a remote controller for this process.

// Hide the console window on release builds for Windows.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]
// The slint 1.6 code generator still emits `core::usize::MAX`; silence that.
#![allow(deprecated)]

mod batch;
mod browser;
mod detail_assoc;
mod detail_manual;
mod detail_window;
mod drop_target;
mod handoff_boot;
mod handoff_dialog;
mod i18n;
mod parity;
#[cfg(test)]
mod popup_tests;
mod quick_add;
mod startup;
mod state;
mod task_actions;
mod tray;
#[cfg(all(test, windows))]
mod ui2027_tests;

use std::sync::Arc;

use usagi::engine::EngineBuilder;
use usagi::paths::Paths;
use usagi::updater::InstallLayout;

slint::include_modules!();

/// Render the startup-heal notice in the user's language. The
/// English text doubles as the i18n catalog key, like every other
/// string in the catalog; `{files}` is substituted after the
/// translation lookup so the lookup sees the bare template.
fn heal_notice_text(heal: &usagi::paths::HealNotice, vietnamese: bool) -> String {
    let (key, files) = match heal {
        usagi::paths::HealNotice::Restored => (
            "UDM restored your tasks and settings from before the update.",
            None,
        ),
        usagi::paths::HealNotice::SetAside { files } => (
            "UDM restored your tasks and settings from before the update. \
             Downloads created after the update were not merged; they are \
             preserved in {files} beside the portable database.",
            Some(files),
        ),
    };
    let text = if vietnamese {
        crate::i18n::vi(key)
    } else {
        key
    };
    match files {
        Some(files) => text.replace("{files}", &files.join(", ")),
        None => text.to_string(),
    }
}

fn main() {
    let paths = match Paths::discover() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("UDM: cannot work out where to store data: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = paths.ensure_dirs() {
        eprintln!(
            "UDM: cannot create data directories at {}: {e}",
            paths.root.display()
        );
        std::process::exit(1);
    }
    init_logging(&paths);

    // The GUI has no console (windows_subsystem = "windows"): without this
    // hook a panic would vanish without a trace. Now it lands in udm.log.
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        tracing::error!(panic = %info, backtrace = %bt, "PANIC");
    }));

    tracing::info!(
        data_dir = %paths.root.display(),
        portable = paths.portable,
        "udm starting"
    );

    // 0.5.0 caps branding: a bridge install (lowercase exe names from
    // the portable zip) renames itself to caps before anything records
    // exe paths. Non-fatal; a failed rename retries on the next start.
    #[cfg(windows)]
    let renamed_running_exe = paths
        .exe_dir
        .as_deref()
        .and_then(usagi::caps::ensure_caps_exe_names);

    // Updater startup: a previous apply left `.old` backups, and may
    // have left stale Firefox archives. Remove them on a background
    // thread (120 tries, 500 ms apart). The previous process may still
    // be exiting. A check stores nothing, and there is no swap journal.
    let update_layout = paths.exe_dir.clone().map(InstallLayout::new);
    // The Apply action sets this flag and quits the event loop; the new
    // exe starts below, after the engine released its databases, so the
    // new build can open them.
    let relaunch_after_apply = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(layout) = &update_layout {
        usagi::updater::finish_previous_update(layout);
    }

    // Installer-quit leftovers (installer/host package unit 2): a
    // dirty marker at startup means the previous quit-for-installer
    // never finished its flush; the rename-aside sweep and the
    // installer's pending-cleanup list are consumed here, once,
    // before the engine starts taking work.
    if usagi::paths::dirty_pending(&paths) {
        tracing::warn!("installer quit: previous shutdown did not complete cleanly");
        usagi::paths::clear_dirty(&paths);
    }
    let mut sweep = usagi::paths::sweep_old_files(&paths.root);
    if let Some(exe_dir) = &paths.exe_dir {
        sweep.extend(usagi::paths::sweep_old_files(exe_dir));
    }
    let cleanup = usagi::paths::apply_pending_cleanup(&paths);
    if !sweep.removed.is_empty() || !cleanup.removed.is_empty() {
        tracing::info!(
            swept = sweep.removed.len(),
            cleaned = cleanup.removed.len(),
            "installer quit: deferred files swept"
        );
    }
    let quit_paths = paths.clone();

    let handoff_paths = paths.clone();
    let engine = match EngineBuilder::new().paths(paths).build() {
        Ok(e) => Arc::new(e),
        Err(usagi::error::Error::DatabaseLocked(p)) => {
            tracing::error!(path = %p.display(), "another udm instance holds the database");
            eprintln!(
                "UDM is already running (the database at {} is locked).",
                p.display()
            );
            std::process::exit(2);
        }
        Err(e) => {
            tracing::error!(error = %e, "engine failed to start");
            eprintln!("UDM: {e}");
            std::process::exit(1);
        }
    };

    tracing::info!("engine ready");
    let handoff = handoff_boot::start(&handoff_paths, engine.clone());

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            tracing::error!(error = %e, "cannot create the window");
            eprintln!("UDM: cannot create the window: {e}");
            std::process::exit(1);
        }
    };
    tracing::info!("window created");

    // Without a window manager (headless CI, Xvfb, bare X11) winit ignores the
    // preferred/min size declared in app.slint and falls back to a small
    // default that clips the downloads table. Ask for the designed size
    // explicitly there; real desktops (Windows, macOS, composited X11/Wayland)
    // honour the .slint declaration on their own.
    #[cfg(all(unix, not(target_os = "macos")))]
    ui.window().set_size(slint::LogicalSize::new(1280.0, 760.0));

    // The winit backend materialises the native window only once the event
    // loop runs, so a pre-run set_size can be dropped on the floor. Re-assert
    // the designed size once from inside the loop (headless X11 only).
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let ui_weak = ui.as_weak();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.window().set_size(slint::LogicalSize::new(1280.0, 760.0));
                }
            });
        });
    }

    // G3: the Start-with-Windows entry appends --minimized when the
    // start_minimized setting is on; the app then starts hidden in the
    // tray (see state::setup). A normal launch shows the window as usual.
    let hidden = std::env::args().any(|a| a == "--minimized");
    let layout = update_layout.clone();
    let relaunch = relaunch_after_apply.clone();
    let eng = engine.clone();
    // 0.5.3 startup heal: if discover() healed a flipped install,
    // the first UI says so (state::setup raises it as a toast).
    let notice = usagi::paths::take_heal_notice()
        .map(|heal| heal_notice_text(&heal, engine.settings().language == "vi"));
    state::setup(&ui, eng, handoff, hidden, notice, layout, relaunch);

    // The Run entry was just re-synced from current_exe(), which can
    // still report the pre-rename name. Repoint it at the caps path.
    #[cfg(windows)]
    if let Some(new_exe) = &renamed_running_exe {
        if startup::is_enabled() {
            startup::repoint_exe(&new_exe.with_file_name("udm.exe"), new_exe);
        }
    }

    tracing::info!("entering event loop");

    // 0.2.3 U1: the app must outlive its window. Both `ui.run()` and
    // `slint::run_event_loop()` quit when the last window hides: Slint
    // keeps a keepalive count of visible windows (plus its own visible
    // SystemTrayIcon components), and hiding the last one posts a quit.
    // UDM's tray comes from the tray_icon crate, which Slint cannot see,
    // so close-to-tray dropped the count to zero and killed the process
    // (and a --minimized start with it). The until-quit variant is the
    // daemon-style loop: it ends only via `slint::quit_event_loop()` —
    // tray Exit, a real close with close-to-tray off, or the
    // update-apply restart paths. A hidden launch stays hidden: setup
    // has already applied the start-hidden state, so only a normal
    // launch is shown here.
    if !hidden {
        let _ = ui.show();
    }
    let result = slint::run_event_loop_until_quit();
    let _ = ui.hide();
    // Graceful: stop the supervisor, flush redb, close QUIC connections.
    engine.shutdown();
    // A completed quit-for-installer clears its dirty marker here,
    // after the flush: a marker still present at the next start means
    // this shutdown never finished (installer/host package unit 2).
    if usagi::paths::clear_dirty(&quit_paths) {
        tracing::info!("installer quit: shutdown completed, dirty marker cleared");
    }
    tracing::info!("udm stopped");

    if let Err(e) = result {
        eprintln!("UDM: window error: {e}");
        std::process::exit(1);
    }

    // An explicit Apply succeeded, so start the new build now. The
    // swap target is the install base's UDM.exe. Arguments carry over
    // (e.g. --minimized). A failed spawn is logged; the files are
    // already swapped, so the next manual start runs the new build.
    if relaunch_after_apply.load(std::sync::atomic::Ordering::SeqCst) {
        if let Some(layout) = &update_layout {
            let exe = layout.base().join(usagi::caps::GUI_EXE);
            let mut command = std::process::Command::new(&exe);
            command.args(std::env::args().skip(1));
            match command.spawn() {
                Ok(_) => tracing::info!(path = %exe.display(), "relaunched the updated build"),
                Err(e) => tracing::error!(
                    path = %exe.display(),
                    error = %e,
                    "cannot relaunch the updated build"
                ),
            }
        }
    }
}

/// Append-only log file in the data directory, capped at ~8 MiB (truncated on
/// start when bigger). Nothing leaves the machine.
fn init_logging(paths: &Paths) {
    let level = match std::env::var("UDM_LOG").ok().as_deref() {
        Some("off") => tracing::Level::ERROR, // "off" still keeps fatal errors
        Some("error") => tracing::Level::ERROR,
        Some("warn") => tracing::Level::WARN,
        Some("debug") => tracing::Level::DEBUG,
        Some("trace") => tracing::Level::TRACE,
        _ => tracing::Level::INFO,
    };
    let file = match std::fs::metadata(&paths.log_file) {
        Ok(m) if m.len() > 8 * 1024 * 1024 => std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&paths.log_file),
        _ => std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&paths.log_file),
    };
    match file {
        Ok(f) => {
            let writer = std::sync::Mutex::new(f);
            tracing_subscriber::fmt()
                .with_writer(writer)
                .with_ansi(false)
                .with_max_level(level)
                .with_target(true)
                .init();
        }
        Err(e) => {
            eprintln!(
                "UDM: cannot open log file {}: {e}",
                paths.log_file.display()
            );
        }
    }
}

#[cfg(test)]
mod heal_notice_tests {
    use super::heal_notice_text;
    use usagi::paths::HealNotice;

    #[test]
    fn restored_notice_renders_in_both_languages() {
        let en = heal_notice_text(&HealNotice::Restored, false);
        assert_eq!(
            en,
            "UDM restored your tasks and settings from before the update."
        );
        let vi = heal_notice_text(&HealNotice::Restored, true);
        assert!(vi.contains("khôi phục"), "vi: {vi}");
        assert!(!vi.contains("{files}"));
    }

    #[test]
    fn set_aside_notice_names_the_backup_files() {
        let heal = HealNotice::SetAside {
            files: vec!["udm.redb.set-aside-1764000000".to_string()],
        };
        let en = heal_notice_text(&heal, false);
        assert!(en.contains("udm.redb.set-aside-1764000000"), "en: {en}");
        assert!(en.contains("not merged"), "en: {en}");
        assert!(!en.contains("{files}"));
        let vi = heal_notice_text(&heal, true);
        assert!(vi.contains("udm.redb.set-aside-1764000000"), "vi: {vi}");
        assert!(!vi.contains("{files}"));
    }
}
