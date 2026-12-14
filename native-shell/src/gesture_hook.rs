use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_LWIN, VK_RWIN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

static STAGE_TOGGLE_PENDING: AtomicBool = AtomicBool::new(false);
static WIN_TAP_PENDING: AtomicBool = AtomicBool::new(false);
static WIN_IS_DOWN: AtomicBool = AtomicBool::new(false);
static WIN_SOLO_CANDIDATE: AtomicBool = AtomicBool::new(false);
static SWALLOW_NEXT_TAB_UP: AtomicBool = AtomicBool::new(false);

const LLKHF_INJECTED_FLAG: u32 = 0x10;

/// RAII low-level keyboard hook that intercepts `Win + Tab` (including Precision Touchpad
/// three-finger swipe up gestures that synthesize `Win + Tab`) so our iPadOS Stage Manager
/// replaces the native Windows Task View cleanly.
pub struct GestureHook {
    hook: HHOOK,
}

impl GestureHook {
    pub fn install() -> Self {
        let hook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0)
                .unwrap_or(HHOOK(std::ptr::null_mut()))
        };
        Self { hook }
    }

    pub fn take_toggle_request(&self) -> bool {
        STAGE_TOGGLE_PENDING.swap(false, Ordering::SeqCst)
    }

    pub fn take_win_tap_request(&self) -> bool {
        WIN_TAP_PENDING.swap(false, Ordering::SeqCst)
    }
}

impl Drop for GestureHook {
    fn drop(&mut self) {
        if !self.hook.is_invalid() {
            unsafe {
                let _ = UnhookWindowsHookEx(self.hook);
            }
        }
    }
}

/// Emit a harmless unassigned virtual key (0xE8) so releasing LWIN after a swallowed
/// `Win + Tab` chord does NOT accidentally trigger the Windows Start Menu.
fn mask_win_key_chord() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0xE8),
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0xE8),
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn ll_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        let vk = kb.vkCode as u16;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        let is_injected = (kb.flags.0 & LLKHF_INJECTED_FLAG) != 0;

        if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
            if is_down {
                let was_down = WIN_IS_DOWN.swap(true, Ordering::SeqCst);
                if !was_down {
                    // Only treat physical Win key presses as solo-tap candidates
                    // so programmatic trigger_start_menu() can still open native Start.
                    WIN_SOLO_CANDIDATE.store(!is_injected, Ordering::SeqCst);
                }
            } else if is_up {
                WIN_IS_DOWN.store(false, Ordering::SeqCst);
                if !is_injected && WIN_SOLO_CANDIDATE.swap(false, Ordering::SeqCst) {
                    mask_win_key_chord();
                    WIN_TAP_PENDING.store(true, Ordering::SeqCst);
                }
            }
        } else if vk == VK_TAB.0 {
            let win_held = WIN_IS_DOWN.load(Ordering::SeqCst)
                || ((GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
                || ((GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0);

            if is_down && win_held {
                WIN_SOLO_CANDIDATE.store(false, Ordering::SeqCst);
                STAGE_TOGGLE_PENDING.store(true, Ordering::SeqCst);
                SWALLOW_NEXT_TAB_UP.store(true, Ordering::SeqCst);
                mask_win_key_chord();
                return LRESULT(1);
            }
            if is_up && SWALLOW_NEXT_TAB_UP.swap(false, Ordering::SeqCst) {
                return LRESULT(1);
            }
        } else if is_down && vk != 0xE8 {
            // Any other key pressed while Win is held (Win+E, Win+D, Win+R, Win+Shift+S, etc.)
            // cancels solo Win tap so all native Windows shortcuts work 100% normally.
            if WIN_IS_DOWN.load(Ordering::SeqCst) {
                WIN_SOLO_CANDIDATE.store(false, Ordering::SeqCst);
            }
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}
