//! Pure-Rust held-`Alt` switcher state machine (`Idle <-> AppCycle <-> WindowCycle`).
//!
//! Zero Win32 imports so every transition and edge case is unit-testable on any host.

/// Physical scan code for the `` ` `` / `~` key directly above `Tab` on ANSI/ISO keyboards.
/// Matching scan code instead of `vkCode` keeps `Alt+~` layout-independent.
pub const SCAN_CODE_TILDE: u32 = 0x29;

/// Top-level switcher mode during a held-`Alt` session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Idle = 0,
    AppCycle = 1,
    WindowCycle = 2,
}

/// Platform-neutral keys relevant to the switcher state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    AltLeft,
    AltRight,
    ShiftLeft,
    ShiftRight,
    Tab,
    Escape,
    Left,
    Right,
    Up,
    Down,
    Q,
    W,
    /// Digit keys `1..=9`.
    Digit(u8),
    Other,
}

/// Normalized keyboard event fed into [`StateMachine::handle_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub scan_code: u32,
    pub is_down: bool,
}

/// Lightweight, allocation-free command emitted to the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiEvent {
    OpenApps { reverse: bool },
    CycleApps { reverse: bool },
    OpenWindows { reverse: bool },
    CycleWindows { reverse: bool },
    MoveSelection { delta: i8 },
    Jump(u8),
    CloseWindow,
    QuitApp,
    Commit,
    Cancel,
}

/// Decision returned to the `WH_KEYBOARD_LL` callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateAction {
    /// Pass keystroke through to Windows via `CallNextHookEx`.
    Pass,
    /// Suppress keystroke (`return 1`) and optionally emit a UI event.
    Consume(Option<UiEvent>),
}

/// Held-`Alt` state machine with atomic `AppCycle <-> WindowCycle` chaining.
#[derive(Debug, Clone, Copy)]
pub struct StateMachine {
    mode: Mode,
    alt_left: bool,
    alt_right: bool,
    shift_left: bool,
    shift_right: bool,
}

impl Default for StateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StateMachine {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mode: Mode::Idle,
            alt_left: false,
            alt_right: false,
            shift_left: false,
            shift_right: false,
        }
    }

    #[must_use]
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    #[must_use]
    pub const fn alt_down(&self) -> bool {
        self.alt_left || self.alt_right
    }

    #[must_use]
    pub const fn shift_down(&self) -> bool {
        self.shift_left || self.shift_right
    }

    /// Clears all latched state (used by panic hook and thread teardown).
    pub fn reset(&mut self) {
        self.mode = Mode::Idle;
        self.alt_left = false;
        self.alt_right = false;
        self.shift_left = false;
        self.shift_right = false;
    }

    /// Reconciles internal `Alt` tracking against `GetAsyncKeyState(VK_MENU)`.
    ///
    /// If Windows reports `Alt` is no longer physically held, clears latched state
    /// and emits [`UiEvent::Commit`] when an overlay session was active so a missed
    /// key-up can never strand the switcher.
    pub fn reconcile_alt(&mut self, alt_physically_down: bool) -> Option<UiEvent> {
        if alt_physically_down || (!self.alt_down() && self.mode == Mode::Idle) {
            return None;
        }
        let was_active = self.mode != Mode::Idle;
        self.mode = Mode::Idle;
        self.alt_left = false;
        self.alt_right = false;
        if was_active {
            Some(UiEvent::Commit)
        } else {
            None
        }
    }

    /// Advances the state machine for one non-injected keyboard event.
    pub fn handle_event(&mut self, event: KeyEvent) -> StateAction {
        match event.key {
            Key::AltLeft => {
                self.alt_left = event.is_down;
                return self.on_alt_transition();
            }
            Key::AltRight => {
                self.alt_right = event.is_down;
                return self.on_alt_transition();
            }
            Key::ShiftLeft => {
                self.shift_left = event.is_down;
                return StateAction::Pass;
            }
            Key::ShiftRight => {
                self.shift_right = event.is_down;
                return StateAction::Pass;
            }
            _ => {}
        }

        // Only intercept chord keys on key-down while Alt is held.
        if !event.is_down {
            return StateAction::Pass;
        }

        if !self.alt_down() {
            return StateAction::Pass;
        }

        let reverse = self.shift_down();

        // Physical scan code 0x29 (`~` / `` ` `` above Tab) chains straight
        // from Idle or AppCycle into WindowCycle without releasing Alt.
        if event.scan_code == SCAN_CODE_TILDE {
            return match self.mode {
                Mode::Idle | Mode::AppCycle => {
                    self.mode = Mode::WindowCycle;
                    StateAction::Consume(Some(UiEvent::OpenWindows { reverse }))
                }
                Mode::WindowCycle => StateAction::Consume(Some(UiEvent::CycleWindows { reverse })),
            };
        }

        match event.key {
            Key::Tab => match self.mode {
                Mode::Idle => {
                    self.mode = Mode::AppCycle;
                    StateAction::Consume(Some(UiEvent::OpenApps { reverse }))
                }
                Mode::AppCycle => StateAction::Consume(Some(UiEvent::CycleApps { reverse })),
                Mode::WindowCycle => StateAction::Consume(Some(UiEvent::CycleWindows { reverse })),
            },
            Key::Down if self.mode == Mode::AppCycle => {
                self.mode = Mode::WindowCycle;
                StateAction::Consume(Some(UiEvent::OpenWindows { reverse: false }))
            }
            Key::Up if self.mode == Mode::WindowCycle => {
                self.mode = Mode::AppCycle;
                StateAction::Consume(Some(UiEvent::OpenApps { reverse: false }))
            }
            Key::Escape if self.mode != Mode::Idle => {
                self.mode = Mode::Idle;
                StateAction::Consume(Some(UiEvent::Cancel))
            }
            Key::Left if self.mode != Mode::Idle => {
                StateAction::Consume(Some(UiEvent::MoveSelection { delta: -1 }))
            }
            Key::Right if self.mode != Mode::Idle => {
                StateAction::Consume(Some(UiEvent::MoveSelection { delta: 1 }))
            }
            Key::Q if self.mode != Mode::Idle => StateAction::Consume(Some(UiEvent::QuitApp)),
            Key::W if self.mode != Mode::Idle => StateAction::Consume(Some(UiEvent::CloseWindow)),
            Key::Digit(n @ 1..=9) if self.mode != Mode::Idle => {
                self.mode = Mode::Idle;
                StateAction::Consume(Some(UiEvent::Jump(n)))
            }
            _ => StateAction::Pass,
        }
    }

    fn on_alt_transition(&mut self) -> StateAction {
        if !self.alt_down() && self.mode != Mode::Idle {
            self.mode = Mode::Idle;
            // Emit Commit while returning Pass so Windows keeps OS Alt key state consistent.
            return StateAction::Pass;
        }
        StateAction::Pass
    }

    /// Checks whether releasing `Alt` would commit an active session.
    ///
    /// Returns `Some(UiEvent::Commit)` when transitioning from `AppCycle`/`WindowCycle`
    /// to `Idle` on an `Alt` key-up event.
    pub fn handle_event_with_commit(&mut self, event: KeyEvent) -> (StateAction, Option<UiEvent>) {
        let was_active = self.mode != Mode::Idle;
        let action = self.handle_event(event);
        let commit = if matches!(event.key, Key::AltLeft | Key::AltRight)
            && !event.is_down
            && was_active
            && self.mode == Mode::Idle
        {
            Some(UiEvent::Commit)
        } else {
            None
        };
        (action, commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(key: Key, scan_code: u32) -> KeyEvent {
        KeyEvent {
            key,
            scan_code,
            is_down: true,
        }
    }

    fn up(key: Key, scan_code: u32) -> KeyEvent {
        KeyEvent {
            key,
            scan_code,
            is_down: false,
        }
    }

    #[test]
    fn alt_tab_then_immediate_alt_tilde_releases_cleanly_to_idle() {
        let mut sm = StateMachine::new();

        // Alt down passes through.
        assert_eq!(sm.handle_event(down(Key::AltLeft, 0x38)), StateAction::Pass);
        assert_eq!(sm.mode(), Mode::Idle);

        // Alt+Tab opens AppCycle.
        assert_eq!(
            sm.handle_event(down(Key::Tab, 0x0F)),
            StateAction::Consume(Some(UiEvent::OpenApps { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::AppCycle);

        // Immediate physical scan code 0x29 (layout-independent ~/` key) chains straight
        // into WindowCycle without releasing Alt.
        assert_eq!(
            sm.handle_event(down(Key::Other, SCAN_CODE_TILDE)),
            StateAction::Consume(Some(UiEvent::OpenWindows { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::WindowCycle);

        // Second tap cycles same-app windows.
        assert_eq!(
            sm.handle_event(down(Key::Other, SCAN_CODE_TILDE)),
            StateAction::Consume(Some(UiEvent::CycleWindows { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::WindowCycle);

        // Releasing Alt commits and ends cleanly in Idle (zero sticky overlay).
        let (action, commit) = sm.handle_event_with_commit(up(Key::AltLeft, 0x38));
        assert_eq!(action, StateAction::Pass);
        assert_eq!(commit, Some(UiEvent::Commit));
        assert_eq!(sm.mode(), Mode::Idle);
        assert!(!sm.alt_down());
    }

    #[test]
    fn escape_cancels_back_to_idle() {
        let mut sm = StateMachine::new();
        sm.handle_event(down(Key::AltLeft, 0x38));
        sm.handle_event(down(Key::Tab, 0x0F));
        assert_eq!(sm.mode(), Mode::AppCycle);

        assert_eq!(
            sm.handle_event(down(Key::Escape, 0x01)),
            StateAction::Consume(Some(UiEvent::Cancel))
        );
        assert_eq!(sm.mode(), Mode::Idle);

        // Subsequent Alt release must not emit Commit after Cancel.
        let (action, commit) = sm.handle_event_with_commit(up(Key::AltLeft, 0x38));
        assert_eq!(action, StateAction::Pass);
        assert_eq!(commit, None);
    }

    #[test]
    fn shift_reverses_direction_for_tab_and_tilde() {
        let mut sm = StateMachine::new();
        sm.handle_event(down(Key::AltLeft, 0x38));
        assert_eq!(
            sm.handle_event(down(Key::ShiftLeft, 0x2A)),
            StateAction::Pass
        );

        assert_eq!(
            sm.handle_event(down(Key::Tab, 0x0F)),
            StateAction::Consume(Some(UiEvent::OpenApps { reverse: true }))
        );
        assert_eq!(
            sm.handle_event(down(Key::Tab, 0x0F)),
            StateAction::Consume(Some(UiEvent::CycleApps { reverse: true }))
        );
        assert_eq!(
            sm.handle_event(down(Key::Other, SCAN_CODE_TILDE)),
            StateAction::Consume(Some(UiEvent::OpenWindows { reverse: true }))
        );

        // Releasing Shift returns to forward direction.
        assert_eq!(sm.handle_event(up(Key::ShiftLeft, 0x2A)), StateAction::Pass);
        assert_eq!(
            sm.handle_event(down(Key::Other, SCAN_CODE_TILDE)),
            StateAction::Consume(Some(UiEvent::CycleWindows { reverse: false }))
        );
    }

    #[test]
    fn q_w_arrows_and_digits_work_while_active() {
        let mut sm = StateMachine::new();
        sm.handle_event(down(Key::AltLeft, 0x38));
        sm.handle_event(down(Key::Tab, 0x0F));

        assert_eq!(
            sm.handle_event(down(Key::Left, 0x4B)),
            StateAction::Consume(Some(UiEvent::MoveSelection { delta: -1 }))
        );
        assert_eq!(
            sm.handle_event(down(Key::Right, 0x4D)),
            StateAction::Consume(Some(UiEvent::MoveSelection { delta: 1 }))
        );
        assert_eq!(
            sm.handle_event(down(Key::W, 0x11)),
            StateAction::Consume(Some(UiEvent::CloseWindow))
        );
        assert_eq!(
            sm.handle_event(down(Key::Q, 0x10)),
            StateAction::Consume(Some(UiEvent::QuitApp))
        );
        assert_eq!(sm.mode(), Mode::AppCycle);

        // Direct jump 1..=9 commits back to Idle.
        assert_eq!(
            sm.handle_event(down(Key::Digit(3), 0x04)),
            StateAction::Consume(Some(UiEvent::Jump(3)))
        );
        assert_eq!(sm.mode(), Mode::Idle);
    }

    #[test]
    fn reconcile_alt_recovers_from_missed_alt_up() {
        let mut sm = StateMachine::new();
        sm.handle_event(down(Key::AltLeft, 0x38));
        sm.handle_event(down(Key::Tab, 0x0F));
        assert_eq!(sm.mode(), Mode::AppCycle);

        // While Alt is physically down, nothing resets.
        assert_eq!(sm.reconcile_alt(true), None);
        assert_eq!(sm.mode(), Mode::AppCycle);

        // Once Alt is physically up without a key-up event, recovers cleanly.
        assert_eq!(sm.reconcile_alt(false), Some(UiEvent::Commit));
        assert_eq!(sm.mode(), Mode::Idle);
        assert!(!sm.alt_down());
    }

    #[test]
    fn down_enters_window_cycle_tab_advances_and_up_returns_to_app_cycle() {
        let mut sm = StateMachine::new();
        sm.handle_event(down(Key::AltLeft, 0x38));
        sm.handle_event(down(Key::Tab, 0x0F));
        assert_eq!(sm.mode(), Mode::AppCycle);

        // Down arrow enters WindowCycle for selected app group.
        assert_eq!(
            sm.handle_event(down(Key::Down, 0x50)),
            StateAction::Consume(Some(UiEvent::OpenWindows { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::WindowCycle);

        // Tab while in WindowCycle advances to the next window in that group.
        assert_eq!(
            sm.handle_event(down(Key::Tab, 0x0F)),
            StateAction::Consume(Some(UiEvent::CycleWindows { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::WindowCycle);

        // Up arrow returns cleanly to AppCycle.
        assert_eq!(
            sm.handle_event(down(Key::Up, 0x48)),
            StateAction::Consume(Some(UiEvent::OpenApps { reverse: false }))
        );
        assert_eq!(sm.mode(), Mode::AppCycle);
    }

    #[test]
    fn ignores_keys_when_idle_and_alt_up() {
        let mut sm = StateMachine::new();
        assert_eq!(sm.handle_event(down(Key::Tab, 0x0F)), StateAction::Pass);
        assert_eq!(
            sm.handle_event(down(Key::Other, SCAN_CODE_TILDE)),
            StateAction::Pass
        );
        assert_eq!(sm.handle_event(down(Key::Q, 0x10)), StateAction::Pass);
        assert_eq!(sm.handle_event(down(Key::W, 0x11)), StateAction::Pass);
        assert_eq!(
            sm.handle_event(down(Key::Digit(1), 0x02)),
            StateAction::Pass
        );
    }
}
