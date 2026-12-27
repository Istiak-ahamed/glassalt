//! Dedicated minimal `WH_KEYBOARD_LL` hook thread.
//!
//! Runs strictly `GetMessageW` / `DispatchMessageW` — zero COM, disk I/O, or rendering.
//! All state transitions delegate to [`crate::state::StateMachine`].

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_LMENU, VK_LSHIFT, VK_MENU, VK_Q, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_TAB, VK_UP,
    VK_W,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, MSG, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};

use crate::state::{Key, KeyEvent, Mode, StateAction, StateMachine, UiEvent};

/// Private `dwExtraInfo` tag identifying synthetic events emitted by `glassalt`.
pub const GLASSALT_EXTRA_INFO: usize = 0x474C_4153;

static CURRENT_MODE: AtomicU8 = AtomicU8::new(Mode::Idle as u8);
static RESET_REQUESTED: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static HOOK_STATE: RefCell<StateMachine> = const { RefCell::new(StateMachine::new()) };
    static EVENT_TX: RefCell<Option<SyncSender<UiEvent>>> = const { RefCell::new(None) };
}

/// RAII wrapper ensuring `UnhookWindowsHookEx` always runs on exit or unwind.
struct HookGuard(HHOOK);

impl Drop for HookGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was successfully installed on this thread by `SetWindowsHookExW`.
            unsafe {
                UnhookWindowsHookEx(self.0);
            }
        }
    }
}

/// Handle to the running low-level keyboard hook thread.
///
/// Dropping this handle posts `WM_QUIT` to the hook thread and joins it so the
/// underlying `HHOOK` is unhooked cleanly.
pub struct HookHandle {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl HookHandle {
    /// Spawns the dedicated minimal `WH_KEYBOARD_LL` thread.
    ///
    /// Events are forwarded via a non-blocking `try_send` so the hook callback
    /// can never stall past Windows' `LowLevelHooksTimeout`.
    #[allow(dead_code)]
    pub fn spawn(event_tx: SyncSender<UiEvent>) -> Result<Self, String> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let join = thread::Builder::new()
            .name("glassalt-hook".to_owned())
            .spawn(move || {
                // SAFETY: Reading the current thread ID has no preconditions.
                let thread_id = unsafe { GetCurrentThreadId() };

                EVENT_TX.with(|slot| {
                    *slot.borrow_mut() = Some(event_tx);
                });
                HOOK_STATE.with(|state| {
                    state.borrow_mut().reset();
                });
                CURRENT_MODE.store(Mode::Idle as u8, Ordering::Release);
                RESET_REQUESTED.store(false, Ordering::Release);

                // SAFETY: `ll_keyboard_proc` matches `HOOKPROC`, and `hmod = null` is valid
                // for `WH_KEYBOARD_LL` global low-level hooks.
                let hook = unsafe {
                    SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(ll_keyboard_proc),
                        std::ptr::null_mut(),
                        0,
                    )
                };
                if hook.is_null() {
                    let _ =
                        ready_tx.send(Err("SetWindowsHookExW(WH_KEYBOARD_LL) failed".to_owned()));
                    EVENT_TX.with(|slot| {
                        *slot.borrow_mut() = None;
                    });
                    return;
                }

                let _guard = HookGuard(hook);
                let _ = ready_tx.send(Ok(thread_id));

                // Minimal message pump: zero COM, I/O, or rendering on this thread.
                let mut msg = MSG::default();
                // SAFETY: `msg` is a valid writable `MSG` struct on this thread's stack.
                while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                HOOK_STATE.with(|state| {
                    state.borrow_mut().reset();
                });
                EVENT_TX.with(|slot| {
                    *slot.borrow_mut() = None;
                });
                CURRENT_MODE.store(Mode::Idle as u8, Ordering::Release);
            })
            .map_err(|e| format!("failed to spawn hook thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                join: Some(join),
            }),
            Ok(Err(err)) => {
                let _ = join.join();
                Err(err)
            }
            Err(_) => {
                let _ = join.join();
                Err("hook thread exited before signaling readiness".to_owned())
            }
        }
    }

    /// Returns the last published [`Mode`] without locking.
    #[allow(dead_code)]
    #[must_use]
    pub fn current_mode() -> Mode {
        match CURRENT_MODE.load(Ordering::Acquire) {
            1 => Mode::AppCycle,
            2 => Mode::WindowCycle,
            _ => Mode::Idle,
        }
    }

    /// Requests the hook thread to clear any latched modifier/mode state.
    /// Safe to call from a panic hook.
    pub fn request_reset() {
        RESET_REQUESTED.store(true, Ordering::Release);
        CURRENT_MODE.store(Mode::Idle as u8, Ordering::Release);
    }

    /// Pauses or resumes `Alt+Tab` interception without unhooking.
    pub fn set_paused(paused: bool) {
        PAUSED.store(paused, Ordering::Release);
        if paused {
            Self::request_reset();
        }
    }

    /// Returns whether interception is currently paused.
    #[must_use]
    pub fn is_paused() -> bool {
        PAUSED.load(Ordering::Acquire)
    }
}

impl Drop for HookHandle {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            // SAFETY: Posting `WM_QUIT` to our own hook thread is always valid.
            unsafe {
                PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
            }
            let _ = join.join();
        }
    }
}

fn map_vk(vk: u32) -> Key {
    match vk as u16 {
        VK_LMENU => Key::AltLeft,
        VK_RMENU => Key::AltRight,
        VK_LSHIFT => Key::ShiftLeft,
        VK_RSHIFT => Key::ShiftRight,
        VK_TAB => Key::Tab,
        VK_ESCAPE => Key::Escape,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_Q => Key::Q,
        VK_W => Key::W,
        VK_1 => Key::Digit(1),
        VK_2 => Key::Digit(2),
        VK_3 => Key::Digit(3),
        VK_4 => Key::Digit(4),
        VK_5 => Key::Digit(5),
        VK_6 => Key::Digit(6),
        VK_7 => Key::Digit(7),
        VK_8 => Key::Digit(8),
        VK_9 => Key::Digit(9),
        _ => Key::Other,
    }
}

#[inline]
fn alt_is_physically_down() -> bool {
    // SAFETY: `GetAsyncKeyState` takes a virtual key code and has no memory preconditions.
    unsafe { (GetAsyncKeyState(VK_MENU as i32) as u16 & 0x8000) != 0 }
}

#[inline]
fn emit_event(ev: UiEvent) {
    EVENT_TX.with(|slot| {
        if let Some(tx) = slot.borrow().as_ref() {
            let _ = tx.try_send(ev);
        }
    });
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 || lparam == 0 {
        // SAFETY: Forwarding unhandled events to the next hook in the chain.
        return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
    }

    // SAFETY: For `HC_ACTION`, Windows guarantees `lparam` points to a valid `KBDLLHOOKSTRUCT`.
    let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };

    // Ignore injected/synthetic events and our own extra-info tag to prevent recursion.
    if (info.flags & LLKHF_INJECTED) != 0 || info.dwExtraInfo == GLASSALT_EXTRA_INFO {
        return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
    }

    // When paused from the system tray, pass Alt+Tab straight to Windows default.
    if PAUSED.load(Ordering::Acquire) {
        if RESET_REQUESTED.swap(false, Ordering::AcqRel) {
            HOOK_STATE.with(|cell| cell.borrow_mut().reset());
        }
        return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
    }

    let msg = wparam as u32;
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let key = map_vk(info.vkCode);

    let (action, commit, recovery_commit, next_mode) = HOOK_STATE.with(|cell| {
        let mut state = cell.borrow_mut();

        if RESET_REQUESTED.swap(false, Ordering::AcqRel) {
            state.reset();
        }

        // Fallback check so a missed Alt key-up can never leave the switcher stuck.
        let recovery_commit = if !matches!(key, Key::AltLeft | Key::AltRight)
            && (state.alt_down() || state.mode() != Mode::Idle)
        {
            state.reconcile_alt(alt_is_physically_down())
        } else {
            None
        };

        let event = KeyEvent {
            key,
            scan_code: info.scanCode,
            is_down,
        };
        let (action, commit) = state.handle_event_with_commit(event);
        (action, commit, recovery_commit, state.mode())
    });

    CURRENT_MODE.store(next_mode as u8, Ordering::Release);

    if let Some(ev) = recovery_commit {
        emit_event(ev);
    }
    if let Some(ev) = commit {
        emit_event(ev);
    }

    match action {
        StateAction::Consume(Some(ev)) => {
            emit_event(ev);
            1
        }
        StateAction::Consume(None) => 1,
        // SAFETY: Forwarding non-consumed events to the next hook in the chain.
        StateAction::Pass => unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) },
    }
}
