//! Event-driven window index and deterministic app grouper.
//!
//! Seeds once via `EnumWindows`, tracks live MRU updates via out-of-context
//! `SetWinEventHook(WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)`, filters
//! ineligible/cloaked/other-desktop windows, and groups deterministically by:
//! 1. `PKEY_AppUserModel_ID` (UWP, Chrome/Edge PWAs)
//! 2. Normalized executable path (`QueryFullProcessImageNameW` with
//!    `PROCESS_QUERY_LIMITED_INFORMATION`)

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

/// Tracked top-level window metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEntry {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub aumid: Option<String>,
    pub exe_path: Option<String>,
    pub group_key: String,
}

/// Windows grouped under a single deterministic app identity in MRU order.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppGroup {
    pub group_key: String,
    pub windows: Vec<WindowEntry>,
}

/// Normalizes an executable path for stable case-insensitive grouping.
#[must_use]
pub fn normalize_exe_path(path: &str) -> String {
    path.trim().replace('/', "\\").to_ascii_lowercase()
}

/// Resolves the deterministic app grouping key.
///
/// Priority:
/// 1. `PKEY_AppUserModel_ID` (UWP apps, Chrome/Edge PWAs, taskbar identities)
/// 2. Normalized executable path (`QueryFullProcessImageNameW`)
/// 3. Fallback `hwnd:` key if neither identity is readable
#[must_use]
pub fn resolve_group_key(aumid: Option<&str>, exe_path: Option<&str>, hwnd: isize) -> String {
    if let Some(id) = aumid.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("aumid:{}", id.to_ascii_lowercase());
    }
    if let Some(path) = exe_path.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("exe:{}", normalize_exe_path(path));
    }
    format!("hwnd:{hwnd:#x}")
}

/// Pure-Rust MRU window index (zero Win32 calls inside state operations).
#[derive(Debug, Clone)]
pub struct WindowIndex {
    entries: Vec<WindowEntry>,
    only_current_desktop: bool,
}

impl Default for WindowIndex {
    fn default() -> Self {
        Self::new(true)
    }
}

impl WindowIndex {
    #[must_use]
    pub const fn new(only_current_desktop: bool) -> Self {
        Self {
            entries: Vec::new(),
            only_current_desktop,
        }
    }

    #[must_use]
    pub const fn only_current_desktop(&self) -> bool {
        self.only_current_desktop
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn entries(&self) -> &[WindowEntry] {
        &self.entries
    }

    /// Inserts or updates a window entry.
    /// When `promote` is true, moves the window to the front (most recently used).
    pub fn upsert(&mut self, entry: WindowEntry, promote: bool) {
        if let Some(pos) = self.entries.iter().position(|w| w.hwnd == entry.hwnd) {
            if promote {
                self.entries.remove(pos);
                self.entries.insert(0, entry);
            } else {
                self.entries[pos] = entry;
            }
        } else if promote {
            self.entries.insert(0, entry);
        } else {
            self.entries.push(entry);
        }
    }

    /// Promotes an existing tracked window to MRU position 0.
    /// Returns `true` if the window was present.
    #[allow(dead_code)]
    pub fn promote(&mut self, hwnd: isize) -> bool {
        if let Some(pos) = self.entries.iter().position(|w| w.hwnd == hwnd) {
            if pos > 0 {
                let entry = self.entries.remove(pos);
                self.entries.insert(0, entry);
            }
            return true;
        }
        false
    }

    /// Updates the title of an existing tracked window.
    /// Returns `true` if the window was present.
    pub fn update_title(&mut self, hwnd: isize, title: String) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|w| w.hwnd == hwnd) {
            entry.title = title;
            return true;
        }
        false
    }

    /// Removes a window by `HWND` (e.g. on `EVENT_OBJECT_DESTROY`).
    pub fn remove(&mut self, hwnd: isize) -> Option<WindowEntry> {
        let pos = self.entries.iter().position(|w| w.hwnd == hwnd)?;
        Some(self.entries.remove(pos))
    }

    /// Prunes destroyed/ineligible windows via `IsWindow` + top-level sync while
    /// preserving the existing MRU order for surviving windows.
    pub fn refresh_from_os(&mut self) {
        let vdm = create_virtual_desktop_manager();
        let fresh = enumerate_windows(self.only_current_desktop, vdm.as_ref());
        let fresh_by_hwnd: HashMap<isize, WindowEntry> =
            fresh.iter().cloned().map(|e| (e.hwnd, e)).collect();

        // Keep surviving windows in existing MRU order with updated metadata.
        let mut merged = Vec::with_capacity(fresh.len());
        let mut seen = std::collections::HashSet::with_capacity(fresh.len());
        for existing in &self.entries {
            // SAFETY: Fast liveness check before retaining an existing HWND.
            let alive = unsafe { IsWindow(Some(HWND(existing.hwnd as *mut _))).as_bool() };
            if alive && let Some(updated) = fresh_by_hwnd.get(&existing.hwnd) {
                merged.push(updated.clone());
                seen.insert(existing.hwnd);
            }
        }

        // Append any newly discovered eligible windows not yet in MRU order.
        for entry in fresh {
            if seen.insert(entry.hwnd) {
                merged.push(entry);
            }
        }

        self.entries = merged;
    }

    /// Replaces the current snapshot (used by startup `EnumWindows` seeding).
    pub fn replace_all(&mut self, entries: Vec<WindowEntry>) {
        self.entries = entries;
    }

    /// Returns windows grouped by `group_key`, preserving MRU order for both
    /// groups and windows within each group.
    #[allow(dead_code)]
    #[must_use]
    pub fn grouped(&self) -> Vec<AppGroup> {
        let mut groups: Vec<AppGroup> = Vec::new();
        let mut group_pos: HashMap<&str, usize> = HashMap::new();

        for entry in &self.entries {
            if let Some(&idx) = group_pos.get(entry.group_key.as_str()) {
                groups[idx].windows.push(entry.clone());
            } else {
                let idx = groups.len();
                group_pos.insert(entry.group_key.as_str(), idx);
                groups.push(AppGroup {
                    group_key: entry.group_key.clone(),
                    windows: vec![entry.clone()],
                });
            }
        }

        groups
    }
}

/// RAII wrapper ensuring `UnhookWinEvent` runs on exit.
struct WinEventHookGuard(HWINEVENTHOOK);

impl Drop for WinEventHookGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was returned by `SetWinEventHook` on this thread.
            unsafe {
                let _ = UnhookWinEvent(self.0);
            }
        }
    }
}

/// RAII wrapper for Win32 `HANDLE` values returned by `OpenProcess`.
struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned handle opened by `OpenProcess`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// RAII guard for apartment-threaded COM initialization.
#[allow(dead_code)]
struct ComGuard(bool);

impl ComGuard {
    #[allow(dead_code)]
    fn init_sta() -> Self {
        // SAFETY: Balancing `CoUninitialize` only when `CoInitializeEx` succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: `CoInitializeEx` succeeded on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

static SHARED_INDEX: OnceLock<Arc<Mutex<WindowIndex>>> = OnceLock::new();

/// Owns the out-of-context `SetWinEventHook` registrations keeping [`WindowIndex`] fresh.
///
/// Must be created and dropped on a thread with an active Win32 message pump.
#[allow(dead_code)]
pub struct WindowTracker {
    _hooks: Vec<WinEventHookGuard>,
    _com: ComGuard,
    index: Arc<Mutex<WindowIndex>>,
}

impl WindowTracker {
    /// Seeds `index` once via `EnumWindows`, then installs out-of-context
    /// `SetWinEventHook` listeners for live MRU updates.
    #[allow(dead_code)]
    pub fn install(index: Arc<Mutex<WindowIndex>>) -> Result<Self, String> {
        let com = ComGuard::init_sta();
        let only_current_desktop = index
            .lock()
            .map(|idx| idx.only_current_desktop())
            .unwrap_or(true);

        let vdm = create_virtual_desktop_manager();
        let seeded = enumerate_windows(only_current_desktop, vdm.as_ref());
        if let Ok(mut idx) = index.lock() {
            idx.replace_all(seeded);
        }

        let _ = SHARED_INDEX.set(Arc::clone(&index));

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY),
            (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
        ];

        let mut hooks = Vec::with_capacity(ranges.len());
        for (min, max) in ranges {
            // SAFETY: `win_event_proc` matches `WINEVENTPROC` and runs out-of-context.
            let hook =
                unsafe { SetWinEventHook(min, max, None, Some(win_event_proc), 0, 0, flags) };
            if hook.is_invalid() {
                return Err(format!(
                    "SetWinEventHook failed for range {min:#x}..={max:#x}"
                ));
            }
            hooks.push(WinEventHookGuard(hook));
        }

        Ok(Self {
            _hooks: hooks,
            _com: com,
            index,
        })
    }

    /// Returns a shared handle to the live [`WindowIndex`].
    #[allow(dead_code)]
    #[must_use]
    pub fn index(&self) -> Arc<Mutex<WindowIndex>> {
        Arc::clone(&self.index)
    }
}

fn create_virtual_desktop_manager() -> Option<IVirtualDesktopManager> {
    // SAFETY: Standard documented COM CLSID for `IVirtualDesktopManager`.
    unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER).ok() }
}

fn enumerate_windows(
    only_current_desktop: bool,
    vdm: Option<&IVirtualDesktopManager>,
) -> Vec<WindowEntry> {
    struct SeedCtx<'a> {
        only_current_desktop: bool,
        vdm: Option<&'a IVirtualDesktopManager>,
        out: Vec<WindowEntry>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live `SeedCtx` on `enumerate_windows`'s stack.
        let ctx = unsafe { &mut *(lparam.0 as *mut SeedCtx<'_>) };
        if is_window_eligible(hwnd, ctx.only_current_desktop, ctx.vdm) {
            ctx.out.push(inspect_window(hwnd));
        }
        BOOL(1)
    }

    let mut ctx = SeedCtx {
        only_current_desktop,
        vdm,
        out: Vec::new(),
    };

    // SAFETY: `ctx` outlives the synchronous `EnumWindows` call.
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&raw mut ctx) as isize));
    }

    ctx.out
}

fn is_window_eligible(
    hwnd: HWND,
    only_current_desktop: bool,
    vdm: Option<&IVirtualDesktopManager>,
) -> bool {
    // SAFETY: Querying window attributes on a candidate `HWND`.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }

        // Skip owned windows unless explicitly marked WS_EX_APPWINDOW.
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return false;
        }

        // Skip cloaked windows (suspended UWP apps, other virtual desktops, shell-hidden).
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        if hr.is_ok() && cloaked != 0 {
            return false;
        }

        if only_current_desktop
            && let Some(manager) = vdm
            && let Ok(on_current) = manager.IsWindowOnCurrentVirtualDesktop(hwnd)
            && !on_current.as_bool()
        {
            return false;
        }
    }

    true
}

fn inspect_window(hwnd: HWND) -> WindowEntry {
    let mut pid: u32 = 0;
    // SAFETY: `pid` is a valid writable `u32` on the stack.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
    }
    let title = query_title(hwnd);
    let aumid = query_aumid(hwnd);
    let exe_path = query_exe_path(pid);
    let group_key = resolve_group_key(aumid.as_deref(), exe_path.as_deref(), hwnd.0 as isize);

    WindowEntry {
        hwnd: hwnd.0 as isize,
        pid,
        title,
        aumid,
        exe_path,
        group_key,
    }
}

fn query_title(hwnd: HWND) -> String {
    // SAFETY: Reading window text length and copying UTF-16 into a sized buffer.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let written = GetWindowTextW(hwnd, &mut buf);
        if written <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

fn query_aumid(hwnd: HWND) -> Option<String> {
    // Documented `PKEY_AppUserModel_ID` from Windows SDK `propkey.h` (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`, 5).
    const PKEY_APP_USER_MODEL_ID: windows::Win32::Foundation::PROPERTYKEY =
        windows::Win32::Foundation::PROPERTYKEY {
            fmtid: windows::core::GUID::from_u128(0x9f4c_2855_9f79_4b39_a8d0_e1d4_2de1_d5f3),
            pid: 5,
        };

    // SAFETY: Querying `PKEY_AppUserModel_ID` from the window's shell property store.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let value = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let text = value.to_string();
        if text.is_empty() { None } else { Some(text) }
    }
}

fn query_exe_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `PROCESS_QUERY_LIMITED_INFORMATION` succeeds even on elevated processes under UIPI.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let _guard = ProcessHandle(handle);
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
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..size as usize]))
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.is_invalid() {
        return;
    }

    let Some(shared) = SHARED_INDEX.get() else {
        return;
    };

    let hwnd_key = hwnd.0 as isize;

    match event {
        EVENT_OBJECT_DESTROY => {
            if let Ok(mut idx) = shared.lock() {
                idx.remove(hwnd_key);
            }
        }
        EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MINIMIZEEND => {
            let only_current = shared
                .lock()
                .map(|idx| idx.only_current_desktop())
                .unwrap_or(true);
            let vdm = create_virtual_desktop_manager();
            if is_window_eligible(hwnd, only_current, vdm.as_ref()) {
                let entry = inspect_window(hwnd);
                if let Ok(mut idx) = shared.lock() {
                    idx.upsert(entry, true);
                }
            } else if event == EVENT_SYSTEM_FOREGROUND
                && let Ok(mut idx) = shared.lock()
            {
                idx.remove(hwnd_key);
            }
        }
        EVENT_OBJECT_CREATE | EVENT_OBJECT_SHOW => {
            let only_current = shared
                .lock()
                .map(|idx| idx.only_current_desktop())
                .unwrap_or(true);
            let vdm = create_virtual_desktop_manager();
            if is_window_eligible(hwnd, only_current, vdm.as_ref()) {
                let entry = inspect_window(hwnd);
                if let Ok(mut idx) = shared.lock() {
                    idx.upsert(entry, false);
                }
            }
        }
        EVENT_OBJECT_HIDE => {
            if let Ok(mut idx) = shared.lock() {
                idx.remove(hwnd_key);
            }
        }
        EVENT_SYSTEM_MINIMIZESTART => {
            // Keep minimized windows tracked if still eligible; remove if closed/cloaked.
            let only_current = shared
                .lock()
                .map(|idx| idx.only_current_desktop())
                .unwrap_or(true);
            let vdm = create_virtual_desktop_manager();
            if !is_window_eligible(hwnd, only_current, vdm.as_ref())
                && let Ok(mut idx) = shared.lock()
            {
                idx.remove(hwnd_key);
            }
        }
        EVENT_OBJECT_NAMECHANGE => {
            let title = query_title(hwnd);
            if let Ok(mut idx) = shared.lock() {
                idx.update_title(hwnd_key, title);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(hwnd: isize, title: &str, aumid: Option<&str>, exe: Option<&str>) -> WindowEntry {
        let group_key = resolve_group_key(aumid, exe, hwnd);
        WindowEntry {
            hwnd,
            pid: hwnd as u32,
            title: title.to_owned(),
            aumid: aumid.map(str::to_owned),
            exe_path: exe.map(str::to_owned),
            group_key,
        }
    }

    #[test]
    fn group_key_prefers_aumid_over_exe_path_and_normalizes() {
        assert_eq!(
            resolve_group_key(
                Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
                Some(r"C:\Windows\explorer.exe"),
                1
            ),
            "aumid:microsoft.windowsterminal_8wekyb3d8bbwe!app"
        );
        assert_eq!(
            resolve_group_key(None, Some("C:/Program Files/App/App.EXE"), 2),
            r"exe:c:\program files\app\app.exe"
        );
        assert_eq!(resolve_group_key(Some("  "), None, 0x2a), "hwnd:0x2a");
    }

    #[test]
    fn mru_promotion_and_grouping_preserve_order() {
        let mut idx = WindowIndex::new(true);

        idx.upsert(
            make_entry(1, "Tab 1", Some("Chrome"), Some(r"C:\chrome.exe")),
            false,
        );
        idx.upsert(
            make_entry(2, "Editor", None, Some(r"C:\Code\Code.exe")),
            false,
        );
        idx.upsert(
            make_entry(3, "Tab 2", Some("chrome"), Some(r"C:\chrome.exe")),
            false,
        );

        let groups = idx.grouped();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].group_key, "aumid:chrome");
        assert_eq!(
            groups[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(groups[1].group_key, r"exe:c:\code\code.exe");

        // Promote Code window -> Code group moves to front.
        assert!(idx.promote(2));
        let groups = idx.grouped();
        assert_eq!(groups[0].group_key, r"exe:c:\code\code.exe");
        assert_eq!(groups[1].group_key, "aumid:chrome");

        // Promote second Chrome window -> Chrome moves to front with hwnd 3 before hwnd 1.
        assert!(idx.promote(3));
        let groups = idx.grouped();
        assert_eq!(groups[0].group_key, "aumid:chrome");
        assert_eq!(
            groups[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(),
            vec![3, 1]
        );
    }

    #[test]
    fn remove_and_title_update_clean_up_groups() {
        let mut idx = WindowIndex::new(true);
        idx.upsert(
            make_entry(10, "Old Title", None, Some(r"C:\notepad.exe")),
            true,
        );
        assert!(idx.update_title(10, "New Title".to_owned()));
        assert_eq!(idx.entries()[0].title, "New Title");

        let removed = idx.remove(10);
        assert!(removed.is_some());
        assert!(idx.is_empty());
        assert!(idx.grouped().is_empty());
        assert!(!idx.promote(10));
        assert!(!idx.update_title(10, "Ghost".to_owned()));
    }
}
