//! Minimal native Win32 `Shell_NotifyIconW` system tray icon with right-click menu.
//!
//! Zero extra crates; RAII `Drop` removes the tray icon and destroys its message window.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, HICON, IDI_APPLICATION, LoadIconW, MB_ICONINFORMATION, MB_OK, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MessageBoxW, RegisterClassW, SetForegroundWindow, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WM_APP, WM_LBUTTONDBLCLK,
    WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
};
use windows::core::{HSTRING, w};

use crate::hook::HookHandle;

const WM_TRAY_ICON: u32 = WM_APP + 42;
const TRAY_ICON_ID: u32 = 1;

const CMD_TOGGLE_PAUSE: u32 = 1001;
const CMD_WELCOME: u32 = 1002;
const CMD_EXIT: u32 = 1003;

static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// RAII handle owning the system tray icon and its hidden message window.
pub struct TrayIcon {
    hwnd: HWND,
    nid: NOTIFYICONDATAW,
}

impl TrayIcon {
    /// Creates the hidden message window and registers the system tray icon.
    pub fn create() -> Result<Self, String> {
        let class_name = w!("glassalt_tray_class");
        EXIT_REQUESTED.store(false, Ordering::Release);

        // SAFETY: Registering the tray message-window class once and adding a tray icon.
        unsafe {
            let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            CLASS_REGISTERED.get_or_init(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: class_name,
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("glassalt tray"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(tray) failed: {e}"))?;

            let icon: HICON = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_ICON_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY_ICON,
                hIcon: icon,
                ..Default::default()
            };

            let tip = format!("glassalt v{}", env!("CARGO_PKG_VERSION"));
            for (dst, ch) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
                *dst = ch;
            }

            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                let _ = DestroyWindow(hwnd);
                return Err("Shell_NotifyIconW(NIM_ADD) failed".to_owned());
            }

            Ok(Self { hwnd, nid })
        }
    }

    /// Returns `true` after the user clicks **Exit glassalt** in the tray menu.
    #[must_use]
    pub fn exit_requested() -> bool {
        EXIT_REQUESTED.load(Ordering::Acquire)
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        // SAFETY: Removing the icon and destroying the message window we own.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Shows the concise native welcome / controls notice.
pub fn show_welcome_dialog() {
    let title = HSTRING::from(format!("glassalt v{}", env!("CARGO_PKG_VERSION")));
    let body = HSTRING::from(
        "glassalt is running in your Windows system tray.\n\n\
         Controls (while holding Alt):\n\
           • Alt + Tab / Shift+Tab : Cycle grouped apps\n\
           • Alt + ~ (above Tab)   : Cycle windows of selected app\n\
           • 1–9                   : Direct jump\n\
           • W / Q                 : Close window / Quit app group\n\
           • Esc                   : Cancel\n\n\
         Right-click the tray icon to Pause, reopen this guide, or Exit.",
    );
    // SAFETY: Standard informational `MessageBoxW`.
    unsafe {
        let _ = MessageBoxW(None, &body, &title, MB_OK | MB_ICONINFORMATION);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY_ICON {
        let event = (lparam.0 as u32) & 0xFFFF;
        if event == WM_RBUTTONUP {
            // SAFETY: Displaying the synchronous tray popup menu on the owner HWND's thread.
            unsafe {
                show_context_menu(hwnd);
            }
            return LRESULT(0);
        } else if event == WM_LBUTTONDBLCLK {
            show_welcome_dialog();
            return LRESULT(0);
        }
    }
    // SAFETY: Default window procedure for unhandled messages.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };

    let header = HSTRING::from(format!("glassalt v{}", env!("CARGO_PKG_VERSION")));
    let pause_label = if HookHandle::is_paused() {
        w!("Resume")
    } else {
        w!("Pause")
    };

    // SAFETY: Building and displaying a synchronous popup menu anchored at cursor.
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &header);
        let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE_PAUSE as usize, pause_label);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_WELCOME as usize,
            w!("Open Startup Welcome / Controls"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT as usize, w!("Exit glassalt"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&raw mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);

        match cmd.0 as u32 {
            CMD_TOGGLE_PAUSE => {
                HookHandle::set_paused(!HookHandle::is_paused());
            }
            CMD_WELCOME => {
                show_welcome_dialog();
            }
            CMD_EXIT => {
                EXIT_REQUESTED.store(true, Ordering::Release);
            }
            _ => {}
        }
    }
}
