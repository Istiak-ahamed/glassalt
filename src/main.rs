#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! `glassalt` — standalone Windows 11 macOS-style `Alt+Tab` window switcher.

mod actions;
mod bench;
mod hook;
mod icons;
mod overlay;
mod state;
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

    let (icon_tx, icon_rx) = mpsc::sync_channel::<IconResult>(64);
    let icon_resolver = IconResolver::spawn(128, icon_tx)?;

    let (event_tx, event_rx) = mpsc::sync_channel::<UiEvent>(64);
    let _hook = HookHandle::spawn(event_tx)?;

    let mut active_mode = Mode::Idle;
    let mut groups: Vec<AppGroup> = Vec::new();
    let mut selected_group = 0usize;
    let mut selected_window = 0usize;
    let mut dirty = false;

    while RUNNING.load(Ordering::Acquire) {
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

        while let Ok(ev) = event_rx.try_recv() {
            match ev {
                UiEvent::OpenApps { reverse } => {
                    if active_mode == Mode::Idle && actions::should_bypass_foreground() {
                        HookHandle::request_reset();
                        continue;
                    }
                    groups = index.lock().map(|i| i.grouped()).unwrap_or_default();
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
                        groups = index.lock().map(|i| i.grouped()).unwrap_or_default();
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
            let _ = overlay.render_and_show(&items, sel);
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
}
