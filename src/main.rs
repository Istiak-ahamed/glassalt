#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! `glassalt` — standalone Windows 11 macOS-style `Alt+Tab` window switcher.

mod actions;
mod bench;
mod config;
mod hook;
mod icons;
mod overlay;
mod settings;
mod state;
mod tray;
mod windows;

use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ::windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use actions::{close_window, focus_window, quit_app_group, resolve_jump_target, run_doctor};
use hook::HookHandle;
use icons::{IconRequest, IconResolver, IconResult};
use overlay::{GlassOverlay, OverlayItem};
use state::{Mode, UiEvent};
use tray::TrayIcon;
use windows::{AppGroup, WindowIndex, WindowTracker};

static RUNNING: AtomicBool = AtomicBool::new(true);

#[derive(Debug, PartialEq, Eq)]
enum CliMode {
    Run,
    Try,
    Bench,
    Doctor,
    Version,
    Help,
}

fn parse_args<I, S>(args: I) -> Result<CliMode, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut mode = CliMode::Run;
    for arg in args.into_iter().skip(1) {
        match arg.as_ref() {
            "--try" => mode = CliMode::Try,
            "--bench" => mode = CliMode::Bench,
            "--doctor" => mode = CliMode::Doctor,
            "--version" | "-V" => mode = CliMode::Version,
            "--help" | "-h" => mode = CliMode::Help,
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(mode)
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    RUNNING.store(false, Ordering::Release);
    1
}

fn main() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        HookHandle::request_reset();
        default_hook(info);
    }));

    let mode = match parse_args(env::args()) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("glassalt: {err}");
            std::process::exit(2);
        }
    };

    match mode {
        CliMode::Version => println!("glassalt {}", env!("CARGO_PKG_VERSION")),
        CliMode::Help => {
            println!("glassalt {}", env!("CARGO_PKG_VERSION"));
            println!("Usage: glassalt [--try | --bench | --doctor | --version | --help]");
        }
        CliMode::Doctor => run_doctor(),
        CliMode::Bench => {
            if let Err(err) = bench::run_bench() {
                eprintln!("glassalt --bench failed: {err}");
                std::process::exit(1);
            }
        }
        CliMode::Try => {
            if let Err(err) = run_interactive(true) {
                eprintln!("glassalt --try failed: {err}");
                std::process::exit(1);
            }
        }
        CliMode::Run => {
            if let Err(err) = run_interactive(false) {
                eprintln!("glassalt failed: {err}");
                std::process::exit(1);
            }
        }
    }
}

fn run_interactive(try_mode: bool) -> Result<(), String> {
    if try_mode {
        // SAFETY: Registering a Ctrl+C handler for clean unhook on exit.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(console_ctrl_handler),
                1,
            );
        }
        println!(
            "glassalt {} --try (zero-write mode)",
            env!("CARGO_PKG_VERSION")
        );
        println!("  Alt+Tab / Shift+Tab : cycle grouped apps");
        println!("  Alt+~ (scan 0x29)   : cycle windows of selected app");
        println!("  1-9                 : jump directly");
        println!("  W / Q               : close window / quit app group (WM_CLOSE)");
        println!("  Esc                 : cancel");
        println!("  Ctrl+C              : exit and unhook cleanly");
    }

    let index = Arc::new(Mutex::new(WindowIndex::new(true)));
    let _tracker = WindowTracker::install(Arc::clone(&index))?;
    let mut overlay = GlassOverlay::create()?;
    let _tray = TrayIcon::create()?;

    if !try_mode {
        tray::show_welcome_dialog();
    }

    let (icon_tx, icon_rx) = mpsc::sync_channel::<IconResult>(64);
    let icon_resolver = IconResolver::spawn(128, icon_tx)?;

    let (event_tx, event_rx) = mpsc::sync_channel::<UiEvent>(64);
    let _hook = HookHandle::spawn(event_tx)?;

    let mut active_mode = Mode::Idle;
    let mut groups: Vec<AppGroup> = Vec::new();
    let mut selected_group = 0usize;
    let mut selected_window = 0usize;
    let mut dirty = false;

    while RUNNING.load(Ordering::Acquire) && !TrayIcon::exit_requested() {
        // Pump Win32 messages required for SetWinEventHook & overlay HWND.
        // SAFETY: Standard non-blocking message pump on the UI thread.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        while let Ok(res) = icon_rx.try_recv() {
            if res.bitmap.is_some() && active_mode != Mode::Idle {
                dirty = true;
            }
        }

        // Open Settings / Welcome from the top-level loop (never re-entrantly inside tray_wnd_proc).
        if TrayIcon::take_settings_request() {
            active_mode = Mode::Idle;
            groups.clear();
            overlay.hide();
            dirty = false;
            HookHandle::request_reset();
            settings::show_settings_dialog();
            HookHandle::request_reset();
            while event_rx.try_recv().is_ok() {}
            continue;
        }
        if TrayIcon::take_welcome_request() {
            active_mode = Mode::Idle;
            groups.clear();
            overlay.hide();
            dirty = false;
            HookHandle::request_reset();
            tray::show_welcome_dialog();
            HookHandle::request_reset();
            while event_rx.try_recv().is_ok() {}
            continue;
        }

        while let Ok(ev) = event_rx.try_recv() {
            match ev {
                UiEvent::OpenApps { reverse } => {
                    if active_mode == Mode::Idle && actions::should_bypass_foreground() {
                        HookHandle::request_reset();
                        continue;
                    }
                    groups = index
                        .lock()
                        .map(|mut i| {
                            i.refresh_from_os();
                            i.grouped()
                        })
                        .unwrap_or_default();
                    if groups.is_empty() {
                        active_mode = Mode::Idle;
                        overlay.hide();
                        continue;
                    }
                    active_mode = Mode::AppCycle;
                    selected_group = initial_index(groups.len(), reverse);
                    selected_window = 0;
                    request_group_icons(&groups, &icon_resolver);
                    dirty = true;
                }
                UiEvent::CycleApps { reverse } if !groups.is_empty() => {
                    selected_group = step_index(selected_group, groups.len(), reverse);
                    selected_window = 0;
                    dirty = true;
                }
                UiEvent::OpenWindows { reverse } => {
                    if active_mode == Mode::Idle && actions::should_bypass_foreground() {
                        HookHandle::request_reset();
                        continue;
                    }
                    if groups.is_empty() {
                        groups = index
                            .lock()
                            .map(|mut i| {
                                i.refresh_from_os();
                                i.grouped()
                            })
                            .unwrap_or_default();
                        selected_group = 0;
                    }
                    if let Some(group) = groups.get(selected_group)
                        && !group.windows.is_empty()
                    {
                        active_mode = Mode::WindowCycle;
                        selected_window = initial_index(group.windows.len(), reverse);
                        request_group_icons(&groups, &icon_resolver);
                        dirty = true;
                    }
                }
                UiEvent::CycleWindows { reverse } => {
                    if let Some(group) = groups.get(selected_group)
                        && !group.windows.is_empty()
                    {
                        selected_window = step_index(selected_window, group.windows.len(), reverse);
                        dirty = true;
                    }
                }
                UiEvent::MoveSelection { delta } => {
                    let reverse = delta < 0;
                    match active_mode {
                        Mode::AppCycle if !groups.is_empty() => {
                            selected_group = step_index(selected_group, groups.len(), reverse);
                            dirty = true;
                        }
                        Mode::WindowCycle => {
                            if let Some(group) = groups.get(selected_group)
                                && !group.windows.is_empty()
                            {
                                selected_window =
                                    step_index(selected_window, group.windows.len(), reverse);
                                dirty = true;
                            }
                        }
                        _ => {}
                    }
                }
                UiEvent::Jump(digit) => {
                    let hwnd = match active_mode {
                        Mode::AppCycle => resolve_jump_target(groups.len(), digit)
                            .and_then(|idx| groups.get(idx))
                            .and_then(|g| g.windows.first())
                            .map(|w| w.hwnd),
                        Mode::WindowCycle => groups.get(selected_group).and_then(|g| {
                            resolve_jump_target(g.windows.len(), digit)
                                .and_then(|idx| g.windows.get(idx))
                                .map(|w| w.hwnd)
                        }),
                        Mode::Idle => None,
                    };
                    if let Some(h) = hwnd {
                        let _ = focus_window(h);
                    }
                    active_mode = Mode::Idle;
                    groups.clear();
                    overlay.hide();
                    dirty = false;
                }
                UiEvent::CloseWindow => {
                    if let Some(group) = groups.get_mut(selected_group) {
                        let idx = match active_mode {
                            Mode::WindowCycle => selected_window.min(group.windows.len() - 1),
                            _ => 0,
                        };
                        if let Some(win) = group.windows.get(idx) {
                            let _ = close_window(win.hwnd);
                            group.windows.remove(idx);
                            if group.windows.is_empty() {
                                groups.remove(selected_group);
                                if selected_group >= groups.len() {
                                    selected_group = groups.len().saturating_sub(1);
                                }
                                selected_window = 0;
                            } else if selected_window >= group.windows.len() {
                                selected_window = group.windows.len().saturating_sub(1);
                            }
                            if groups.is_empty() {
                                active_mode = Mode::Idle;
                                overlay.hide();
                            } else {
                                dirty = true;
                            }
                        }
                    }
                }
                UiEvent::QuitApp => {
                    if let Some(group) = groups.get(selected_group) {
                        let _ = quit_app_group(group);
                        groups.remove(selected_group);
                        if selected_group >= groups.len() {
                            selected_group = groups.len().saturating_sub(1);
                        }
                        selected_window = 0;
                        if groups.is_empty() {
                            active_mode = Mode::Idle;
                            overlay.hide();
                        } else {
                            dirty = true;
                        }
                    }
                }
                UiEvent::Commit => {
                    if active_mode != Mode::Idle {
                        let target = groups
                            .get(selected_group)
                            .and_then(|g| match active_mode {
                                Mode::WindowCycle => g.windows.get(selected_window),
                                _ => g.windows.first(),
                            })
                            .map(|w| w.hwnd);
                        if let Some(hwnd) = target {
                            let _ = focus_window(hwnd);
                        }
                    }
                    active_mode = Mode::Idle;
                    groups.clear();
                    overlay.hide();
                    dirty = false;
                }
                UiEvent::Cancel => {
                    active_mode = Mode::Idle;
                    groups.clear();
                    overlay.hide();
                    dirty = false;
                }
                _ => {}
            }
        }

        if dirty && active_mode != Mode::Idle {
            let (items, sel) = build_overlay_items(
                active_mode,
                &groups,
                selected_group,
                selected_window,
                &icon_resolver,
            );
            let show_tile_labels = active_mode == Mode::WindowCycle;
            let _ = overlay.render_and_show_with_labels(&items, sel, show_tile_labels);
            dirty = false;
        }

        let sleep_ms = if active_mode == Mode::Idle { 10 } else { 2 };
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }

    overlay.hide();
    HookHandle::request_reset();
    Ok(())
}

fn initial_index(len: usize, reverse: bool) -> usize {
    if len <= 1 {
        0
    } else if reverse {
        len - 1
    } else {
        1
    }
}

fn step_index(current: usize, len: usize, reverse: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if reverse {
        if current == 0 { len - 1 } else { current - 1 }
    } else {
        (current + 1) % len
    }
}

fn request_group_icons(groups: &[AppGroup], resolver: &IconResolver) {
    for group in groups {
        if let Some(first) = group.windows.first() {
            resolver.request(IconRequest {
                hwnd: first.hwnd,
                pid: first.pid,
                group_key: group.group_key.clone(),
                exe_path: first.exe_path.clone(),
                target_px: 128,
            });
        }
    }
}

fn build_overlay_items(
    mode: Mode,
    groups: &[AppGroup],
    selected_group: usize,
    selected_window: usize,
    resolver: &IconResolver,
) -> (Vec<OverlayItem>, usize) {
    match mode {
        Mode::WindowCycle => {
            let Some(group) = groups.get(selected_group) else {
                return (Vec::new(), 0);
            };
            let icon = resolver.get_cached(&group.group_key, 128);
            let items = group
                .windows
                .iter()
                .map(|w| OverlayItem {
                    title: w.title.clone(),
                    window_count: 1,
                    icon: icon.clone(),
                })
                .collect();
            (
                items,
                selected_window.min(group.windows.len().saturating_sub(1)),
            )
        }
        _ => {
            let items = groups
                .iter()
                .map(|g| {
                    let title = g
                        .windows
                        .first()
                        .map(|w| w.title.clone())
                        .unwrap_or_default();
                    OverlayItem {
                        title,
                        window_count: g.windows.len(),
                        icon: resolver.get_cached(&g.group_key, 128),
                    }
                })
                .collect();
            (items, selected_group.min(groups.len().saturating_sub(1)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_flags() {
        assert_eq!(parse_args(["glassalt"]), Ok(CliMode::Run));
        assert_eq!(parse_args(["glassalt", "--try"]), Ok(CliMode::Try));
        assert_eq!(parse_args(["glassalt", "--bench"]), Ok(CliMode::Bench));
        assert_eq!(parse_args(["glassalt", "--doctor"]), Ok(CliMode::Doctor));
        assert_eq!(parse_args(["glassalt", "--version"]), Ok(CliMode::Version));
        assert_eq!(parse_args(["glassalt", "-h"]), Ok(CliMode::Help));
    }

    #[test]
    fn rejects_unknown_flag() {
        assert!(parse_args(["glassalt", "--bogus"]).is_err());
    }

    #[test]
    fn app_group_cycles_distinct_windows_on_alt_tilde_and_commits() {
        use crate::state::{Key, KeyEvent, SCAN_CODE_TILDE, StateAction, StateMachine};
        use crate::windows::WindowEntry;

        let group = AppGroup {
            group_key: "aumid:chrome".to_owned(),
            windows: vec![
                WindowEntry {
                    hwnd: 101,
                    pid: 10,
                    title: "Docs".to_owned(),
                    aumid: Some("Chrome".to_owned()),
                    exe_path: Some(r"C:\chrome.exe".to_owned()),
                    group_key: "aumid:chrome".to_owned(),
                },
                WindowEntry {
                    hwnd: 202,
                    pid: 10,
                    title: "GitHub".to_owned(),
                    aumid: Some("Chrome".to_owned()),
                    exe_path: Some(r"C:\chrome.exe".to_owned()),
                    group_key: "aumid:chrome".to_owned(),
                },
                WindowEntry {
                    hwnd: 303,
                    pid: 10,
                    title: "Terminal".to_owned(),
                    aumid: Some("Chrome".to_owned()),
                    exe_path: Some(r"C:\chrome.exe".to_owned()),
                    group_key: "aumid:chrome".to_owned(),
                },
            ],
        };

        let mut sm = StateMachine::new();

        sm.handle_event(KeyEvent {
            key: Key::AltLeft,
            scan_code: 0x38,
            is_down: true,
        });

        // First Alt+~ opens WindowCycle on window index 1 (hwnd 202).
        let a1 = sm.handle_event(KeyEvent {
            key: Key::Other,
            scan_code: SCAN_CODE_TILDE,
            is_down: true,
        });
        assert_eq!(
            a1,
            StateAction::Consume(Some(UiEvent::OpenWindows { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::WindowCycle);
        let selected = initial_index(group.windows.len(), false);
        assert_eq!(group.windows[selected].hwnd, 202);

        // Second Alt+~ advances to hwnd 303.
        let a2 = sm.handle_event(KeyEvent {
            key: Key::Other,
            scan_code: SCAN_CODE_TILDE,
            is_down: true,
        });
        assert_eq!(
            a2,
            StateAction::Consume(Some(UiEvent::CycleWindows { reverse: false }))
        );
        let selected = step_index(selected, group.windows.len(), false);
        assert_eq!(group.windows[selected].hwnd, 303);

        // Releasing Alt commits hwnd 303 and resets cleanly to Idle.
        let (rel, commit) = sm.handle_event_with_commit(KeyEvent {
            key: Key::AltLeft,
            scan_code: 0x38,
            is_down: false,
        });
        assert_eq!(rel, StateAction::Pass);
        assert_eq!(commit, Some(UiEvent::Commit));
        assert_eq!(sm.mode(), Mode::Idle);
        assert_eq!(group.windows[selected].hwnd, 303);
    }
}
