//! Window actions, fullscreen bypass, app blacklist, and `--doctor` diagnostics.
//!
//! All decision logic (`should_bypass`, `resolve_jump_target`, `is_borderless_fullscreen`)
//! is pure Rust with zero Win32 calls so it is fully unit-testable.

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, GWL_STYLE, GetClassNameW,
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, PostMessageW, SM_CMONITORS, SW_RESTORE,
    SetForegroundWindow, ShowWindow, WM_CLOSE, WS_CAPTION, WS_THICKFRAME,
};

use crate::windows::AppGroup;

/// Default process basenames bypassed from `Alt+Tab` interception.
pub const DEFAULT_BLACKLIST_EXES: &[&str] = &[
    "mstsc.exe",
    "vmware.exe",
    "vmconnect.exe",
    "virtualboxvm.exe",
    "lockapp.exe",
    "logonui.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
];

/// Default window classes bypassed (Explorer shell/taskbar surfaces, desktop).
pub const DEFAULT_BLACKLIST_CLASSES: &[&str] = &[
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Progman",
    "WorkerW",
];

/// Platform-neutral rectangle for pure-Rust fullscreen geometry checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Inputs evaluated by [`should_bypass`].
#[derive(Debug, Clone, Copy)]
pub struct BypassInput<'a> {
    pub is_d3d_fullscreen_or_busy: bool,
    pub is_borderless_fullscreen: bool,
    pub exe_path: Option<&'a str>,
    pub class_name: Option<&'a str>,
    pub blacklist_exes: &'a [&'a str],
    pub blacklist_classes: &'a [&'a str],
}

/// Returns `true` when `window` covers the entire `monitor` without window chrome.
#[must_use]
pub const fn is_borderless_fullscreen(window: Bounds, monitor: Bounds, has_chrome: bool) -> bool {
    if has_chrome {
        return false;
    }
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// Extracts the lowercase basename from a Windows or POSIX path.
#[must_use]
pub fn exe_basename(path: &str) -> &str {
    path.trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path.trim())
}

/// Returns `true` if `glassalt` should pass `Alt+Tab` straight through untouched.
#[must_use]
pub fn should_bypass(input: BypassInput<'_>) -> bool {
    if input.is_d3d_fullscreen_or_busy || input.is_borderless_fullscreen {
        return true;
    }

    if let Some(exe) = input.exe_path {
        let base = exe_basename(exe);
        if input
            .blacklist_exes
            .iter()
            .any(|b| b.eq_ignore_ascii_case(base))
        {
            return true;
        }
    }

    if let Some(cls) = input.class_name {
        let trimmed = cls.trim();
        if input
            .blacklist_classes
            .iter()
            .any(|b| b.eq_ignore_ascii_case(trimmed))
        {
            return true;
        }
    }

    false
}

/// Maps a `1..=9` direct-jump key press to a zero-based item index.
#[must_use]
pub const fn resolve_jump_target(item_count: usize, digit: u8) -> Option<usize> {
    if digit < 1 || digit > 9 {
        return None;
    }
    let idx = (digit - 1) as usize;
    if idx < item_count { Some(idx) } else { None }
}

/// Gracefully closes a single window using `WM_CLOSE` (never `TerminateProcess`).
pub fn close_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    // SAFETY: Posting `WM_CLOSE` lets the app prompt for unsaved work cleanly.
    unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() }
}

/// Gracefully closes every window in the selected app group via `WM_CLOSE`.
pub fn quit_app_group(group: &AppGroup) -> usize {
    let mut posted = 0usize;
    for win in &group.windows {
        if close_window(win.hwnd) {
            posted += 1;
        }
    }
    posted
}

/// Restores (if minimized) and activates `hwnd`, bypassing Windows' foreground
/// lock via a brief `AttachThreadInput` handshake when permitted by UIPI.
pub fn focus_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let target = HWND(hwnd as *mut _);
    // SAFETY: Restoring, temporarily attaching thread input, activating, and detaching immediately.
    unsafe {
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        }

        let _ = AllowSetForegroundWindow(ASFW_ANY);

        let our_tid = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let fg_tid = if fg.is_invalid() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let target_tid = GetWindowThreadProcessId(target, None);

        let attached_fg =
            fg_tid != 0 && fg_tid != our_tid && AttachThreadInput(our_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != our_tid
            && target_tid != fg_tid
            && AttachThreadInput(our_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(target);
        let ok = SetForegroundWindow(target).as_bool();

        if attached_target {
            let _ = AttachThreadInput(our_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(our_tid, fg_tid, false);
        }

        ok
    }
}

/// Checks live Windows state to decide whether `Alt+Tab` should bypass `glassalt`.
///
/// Intentionally bypasses only on true exclusive Direct3D fullscreen
/// (`QUNS_RUNNING_D3D_FULL_SCREEN`) or blacklisted apps/shell classes so screen
/// recorders, capture overlays, and `QUNS_BUSY` never cause false-positive skips.
#[must_use]
pub fn should_bypass_foreground() -> bool {
    let is_d3d_fullscreen = is_quns_d3d_fullscreen();
    // SAFETY: Inspecting the foreground window's class and exe path.
    let (exe_path, class_name) = unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            (None, None)
        } else {
            let cls = query_class_name(fg);
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&raw mut pid));
            let exe = query_exe_path(pid);
            (exe, cls)
        }
    };

    should_bypass(BypassInput {
        is_d3d_fullscreen_or_busy: is_d3d_fullscreen,
        is_borderless_fullscreen: false,
        exe_path: exe_path.as_deref(),
        class_name: class_name.as_deref(),
        blacklist_exes: DEFAULT_BLACKLIST_EXES,
        blacklist_classes: DEFAULT_BLACKLIST_CLASSES,
    })
}

fn is_quns_d3d_fullscreen() -> bool {
    // SAFETY: Standard documented Shell notification-state query.
    unsafe {
        match SHQueryUserNotificationState() {
            Ok(state) => state == QUNS_RUNNING_D3D_FULL_SCREEN,
            Err(_) => false,
        }
    }
}

#[allow(dead_code)]
unsafe fn check_foreground_borderless(hwnd: HWND) -> bool {
    let mut win_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &raw mut win_rect) }.is_err() {
        return false;
    }

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut mi) }.as_bool() {
        return false;
    }

    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let has_chrome = (style & (WS_CAPTION.0 | WS_THICKFRAME.0)) != 0;

    is_borderless_fullscreen(
        Bounds {
            left: win_rect.left,
            top: win_rect.top,
            right: win_rect.right,
            bottom: win_rect.bottom,
        },
        Bounds {
            left: mi.rcMonitor.left,
            top: mi.rcMonitor.top,
            right: mi.rcMonitor.right,
            bottom: mi.rcMonitor.bottom,
        },
        has_chrome,
    )
}

unsafe fn query_class_name(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        None
    } else {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Owned handle from `OpenProcess` or `OpenProcessToken`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn query_exe_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `PROCESS_QUERY_LIMITED_INFORMATION` succeeds even on elevated processes under UIPI.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let _guard = OwnedHandle(handle);
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &raw mut size,
        )
        .ok()?;
        if size == 0 {
            None
        } else {
            Some(String::from_utf16_lossy(&buf[..size as usize]))
        }
    }
}

/// Prints concise environment diagnostics for `glassalt --doctor` and exits cleanly.
pub fn run_doctor() {
    println!("glassalt {} --doctor", env!("CARGO_PKG_VERSION"));
    println!("  OS build:     {}", query_windows_version());

    // SAFETY: Querying system monitor count and primary DPI.
    let (monitors, dpi) = unsafe { (GetSystemMetrics(SM_CMONITORS), GetDpiForSystem()) };
    println!(
        "  Display:      {monitors} monitor(s), system DPI {dpi} ({}%)",
        (dpi * 100) / 96
    );

    println!("  D3D11:        {}", probe_d3d11_backend());
    println!(
        "  Elevation:    {}",
        if is_process_elevated() {
            "elevated (can switch elevated windows)"
        } else {
            "standard (asInvoker — UIPI blocks switching away from Admin windows)"
        }
    );
    println!(
        "  Hook probe:   {}",
        match probe_keyboard_hook() {
            Ok(()) => "WH_KEYBOARD_LL install/unhook OK",
            Err(e) => e,
        }
    );
    println!(
        "  Fullscreen:   {}",
        if is_quns_d3d_fullscreen() {
            "active (QUNS_RUNNING_D3D_FULL_SCREEN — bypass engaged)"
        } else {
            "inactive (switcher ready)"
        }
    );
    println!(
        "  Blacklist:    {} exe(s), {} class(es)",
        DEFAULT_BLACKLIST_EXES.len(),
        DEFAULT_BLACKLIST_CLASSES.len()
    );
}

fn query_windows_version() -> String {
    #[repr(C)]
    struct OsVersionInfoExW {
        os_version_info_size: u32,
        major_version: u32,
        minor_version: u32,
        build_number: u32,
        platform_id: u32,
        csd_version: [u16; 128],
        service_pack_major: u16,
        service_pack_minor: u16,
        suite_mask: u16,
        product_type: u8,
        reserved: u8,
    }

    type RtlGetVersionFn = unsafe extern "system" fn(*mut OsVersionInfoExW) -> i32;

    // SAFETY: Calling `ntdll!RtlGetVersion` avoids manifest-compatibility version lies.
    unsafe {
        let Ok(ntdll) =
            windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!("ntdll.dll"))
        else {
            return "unknown".to_owned();
        };
        let Some(proc) = windows::Win32::System::LibraryLoader::GetProcAddress(
            ntdll,
            windows::core::s!("RtlGetVersion"),
        ) else {
            return "unknown".to_owned();
        };
        let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc);
        let mut info = OsVersionInfoExW {
            os_version_info_size: size_of::<OsVersionInfoExW>() as u32,
            major_version: 0,
            minor_version: 0,
            build_number: 0,
            platform_id: 0,
            csd_version: [0; 128],
            service_pack_major: 0,
            service_pack_minor: 0,
            suite_mask: 0,
            product_type: 0,
            reserved: 0,
        };
        if rtl_get_version(&raw mut info) == 0 {
            format!(
                "Windows {}.{} (build {})",
                info.major_version, info.minor_version, info.build_number
            )
        } else {
            "unknown".to_owned()
        }
    }
}

fn probe_d3d11_backend() -> &'static str {
    // SAFETY: Probing hardware D3D11 device creation with WARP fallback.
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        let hw = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut dev),
            None,
            None,
        );
        if hw.is_ok() {
            return "hardware OK";
        }
        let warp = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut dev),
            None,
            None,
        );
        if warp.is_ok() {
            "WARP software fallback"
        } else {
            "unavailable"
        }
    }
}

fn is_process_elevated() -> bool {
    // SAFETY: Querying `TokenElevation` for the current process token.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token).is_err() {
            return false;
        }
        let _guard = OwnedHandle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        if GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &raw mut ret_len,
        )
        .is_err()
        {
            return false;
        }
        elevation.TokenIsElevated != 0
    }
}

fn probe_keyboard_hook() -> Result<(), &'static str> {
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    let handle = crate::hook::HookHandle::spawn(tx)
        .map_err(|_| "WH_KEYBOARD_LL install failed (check security policy / UIPI)")?;
    drop(handle);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input<'a>() -> BypassInput<'a> {
        BypassInput {
            is_d3d_fullscreen_or_busy: false,
            is_borderless_fullscreen: false,
            exe_path: Some(r"C:\Program Files\App\code.exe"),
            class_name: Some("Chrome_WidgetWin_1"),
            blacklist_exes: DEFAULT_BLACKLIST_EXES,
            blacklist_classes: DEFAULT_BLACKLIST_CLASSES,
        }
    }

    #[test]
    fn bypass_allows_normal_desktop_window() {
        assert!(!should_bypass(base_input()));
    }

    #[test]
    fn bypass_triggers_for_fullscreen_or_busy() {
        let mut d3d = base_input();
        d3d.is_d3d_fullscreen_or_busy = true;
        assert!(should_bypass(d3d));

        let mut borderless = base_input();
        borderless.is_borderless_fullscreen = true;
        assert!(should_bypass(borderless));
    }

    #[test]
    fn bypass_matches_blacklisted_exe_and_class_case_insensitively() {
        let mut rdp = base_input();
        rdp.exe_path = Some(r"C:\Windows\System32\MSTSC.EXE");
        assert!(should_bypass(rdp));

        let mut tray = base_input();
        tray.class_name = Some("shell_traywnd");
        assert!(should_bypass(tray));
    }

    #[test]
    fn borderless_fullscreen_checks_chrome_and_bounds() {
        let mon = Bounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let full = Bounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let partial = Bounds {
            left: 100,
            top: 100,
            right: 1200,
            bottom: 900,
        };

        assert!(is_borderless_fullscreen(full, mon, false));
        assert!(!is_borderless_fullscreen(full, mon, true));
        assert!(!is_borderless_fullscreen(partial, mon, false));
    }

    #[test]
    fn resolve_jump_target_maps_one_through_nine_only() {
        assert_eq!(resolve_jump_target(5, 1), Some(0));
        assert_eq!(resolve_jump_target(5, 5), Some(4));
        assert_eq!(resolve_jump_target(5, 6), None);
        assert_eq!(resolve_jump_target(5, 0), None);
        assert_eq!(resolve_jump_target(12, 9), Some(8));
        assert_eq!(resolve_jump_target(12, 10), None);
    }
}
