use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Threading::{CreateMutexW, OpenProcess, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LWIN,
    VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, PeekMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, PM_REMOVE, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::taskbar::{
    dismiss_native_start_menu, is_native_start_menu_foreground, TaskbarGuard,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SEM_FAILCRITICALERRORS: u32 = 0x0001;
const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;
const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;
const EVENT_MODIFY_STATE: u32 = 0x0002;
const WAIT_OBJECT_0: u32 = 0;
const QS_ALLINPUT: u32 = 0x04FF;
const LLKHF_INJECTED_FLAG: u32 = 0x10;

#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn OpenEventW(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn SetEvent(h_event: *mut c_void) -> i32;
    fn ResetEvent(h_event: *mut c_void) -> i32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn SetErrorMode(u_mode: u32) -> u32;
    fn RegisterApplicationRestart(pwz_commandline: *const u16, dw_flags: u32) -> i32;
    fn OpenMutexW(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
}

#[link(name = "user32")]
extern "system" {
    fn MsgWaitForMultipleObjects(
        n_count: u32,
        p_handles: *const *mut c_void,
        f_wait_all: i32,
        dw_milliseconds: u32,
        dw_wake_mask: u32,
    ) -> u32;
}

static SHIELD_ACTIVE: AtomicBool = AtomicBool::new(true);
static SHIELD_WIN_DOWN: AtomicBool = AtomicBool::new(false);
static SHIELD_WIN_SOLO: AtomicBool = AtomicBool::new(false);
static SUPERVISOR_TAP_EVENT: AtomicUsize = AtomicUsize::new(0);

/// Suppress Windows WER crash dialogs, register OS-level restart recovery for the supervisor,
/// and install a silent panic logger so unexpected worker panics self-heal in milliseconds.
pub fn install_crash_shield(is_worker: bool) {
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        if !is_worker {
            let _ = RegisterApplicationRestart(w!("").as_ptr(), 0);
        }
    }

    std::panic::set_hook(Box::new(move |info| {
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let dir = std::path::Path::new(&local_app).join("WinNativeShell");
            let _ = std::fs::create_dir_all(&dir);
            let log_path = dir.join("crash.log");
            let role = if is_worker { "worker" } else { "supervisor" };
            let line = format!("[{role}] panic: {info}\n");
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)
            {
                let _ = f.write_all(line.as_bytes());
            }
        }
        if is_worker {
            // Exit immediately so Supervisor's kernel handle wait respawns UI worker in ~15ms
            std::process::exit(101);
        }
    }));
}

/// Signal any running Supervisor + UI Worker pair to exit cleanly and restore the native taskbar.
pub fn signal_stop_all() {
    unsafe {
        let ev = CreateEventW(
            std::ptr::null(),
            1,
            0,
            w!("Local\\WinNativeShell_StopEvent").as_ptr(),
        );
        if !ev.is_null() {
            SetEvent(ev);
        }
        // Wait up to 800ms for Supervisor mutex to disappear
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            let m = OpenMutexW(
                SYNCHRONIZE_ACCESS,
                0,
                w!("Local\\WinNativeShell_SupervisorMutex").as_ptr(),
            );
            if m.is_null() {
                break;
            }
            let _ = CloseHandle(HANDLE(m));
            std::thread::sleep(Duration::from_millis(25));
        }
        if !ev.is_null() {
            ResetEvent(ev);
            let _ = CloseHandle(HANDLE(ev));
        }
    }
}

fn mask_win_key_chord_shield() {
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

unsafe extern "system" fn supervisor_ll_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Zero-overhead fast path while UI Worker is healthy and handling its own GestureHook
    if !SHIELD_ACTIVE.load(Ordering::Acquire) {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    if code >= 0 && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        let vk = kb.vkCode as u16;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        let is_injected = (kb.flags.0 & LLKHF_INJECTED_FLAG) != 0;

        if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
            if is_down {
                if !SHIELD_WIN_DOWN.swap(true, Ordering::SeqCst) {
                    SHIELD_WIN_SOLO.store(!is_injected, Ordering::SeqCst);
                }
            } else if is_up {
                SHIELD_WIN_DOWN.store(false, Ordering::SeqCst);
                if !is_injected && SHIELD_WIN_SOLO.swap(false, Ordering::SeqCst) {
                    mask_win_key_chord_shield();
                    let ev = SUPERVISOR_TAP_EVENT.load(Ordering::Relaxed) as *mut c_void;
                    if !ev.is_null() {
                        SetEvent(ev);
                    }
                }
            }
        } else if is_down && vk != 0xE8 && SHIELD_WIN_DOWN.load(Ordering::SeqCst) {
            SHIELD_WIN_SOLO.store(false, Ordering::SeqCst);
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}

fn pump_supervisor_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn spawn_worker_process() -> Option<Child> {
    let exe = std::env::current_exe().ok()?;
    Command::new(exe)
        .arg("--worker")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()
}

/// System-level Watchdog Supervisor:
/// - Holds the primary `TaskbarGuard` so native `Shell_TrayWnd` never flashes during worker restarts.
/// - Holds a fallback `WH_KEYBOARD_LL` Win-key shield during boot and ~15ms worker crash recoveries.
/// - Monitors the UI worker's kernel process handle via `MsgWaitForMultipleObjects` for 0ms crash detection.
pub fn run_supervisor(mut adopt_pid: Option<u32>) {
    install_crash_shield(false);

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let _sup_mutex = unsafe {
        let m = CreateMutexW(None, true, w!("Local\\WinNativeShell_SupervisorMutex"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        m
    };

    let (stop_ev, ready_ev, tap_ev) = unsafe {
        let s = CreateEventW(
            std::ptr::null(),
            1,
            0,
            w!("Local\\WinNativeShell_StopEvent").as_ptr(),
        );
        let r = CreateEventW(
            std::ptr::null(),
            1,
            0,
            w!("Local\\WinNativeShell_WorkerReady").as_ptr(),
        );
        let t = CreateEventW(
            std::ptr::null(),
            1,
            0,
            w!("Local\\WinNativeShell_PendingWinTap").as_ptr(),
        );
        if !s.is_null() {
            ResetEvent(s);
        }
        (s, r, t)
    };
    SUPERVISOR_TAP_EVENT.store(tap_ev as usize, Ordering::SeqCst);

    let mut taskbar_guard = TaskbarGuard::new();
    if is_native_start_menu_foreground() {
        dismiss_native_start_menu();
        unsafe {
            if !tap_ev.is_null() {
                SetEvent(tap_ev);
            }
        }
    }

    let shield_hook = unsafe {
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(supervisor_ll_keyboard_proc), None, 0)
            .unwrap_or(HHOOK(std::ptr::null_mut()))
    };

    let mut recent_crashes: Vec<Instant> = Vec::new();

    'outer: loop {
        pump_supervisor_messages();
        unsafe {
            if !stop_ev.is_null() && WaitForSingleObject(stop_ev, 0) == WAIT_OBJECT_0 {
                break 'outer;
            }
        }

        // Either adopt an already-live worker (mutual self-healing) or spawn a fresh UI worker
        let mut child_opt: Option<Child> = None;
        let mut adopted_handle: Option<HANDLE> = None;

        if let Some(pid) = adopt_pid.take() {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
                if !h.is_invalid() {
                    SHIELD_ACTIVE.store(false, Ordering::Release);
                    adopted_handle = Some(h);
                }
            }
        }

        if adopted_handle.is_none() {
            SHIELD_ACTIVE.store(true, Ordering::Release);
            unsafe {
                if !ready_ev.is_null() {
                    ResetEvent(ready_ev);
                }
            }
            child_opt = spawn_worker_process();
            if child_opt.is_none() {
                // Binary temporarily locked or inaccessible; keep shielding Win key and retry shortly
                let retry_until = Instant::now() + Duration::from_millis(250);
                while Instant::now() < retry_until {
                    pump_supervisor_messages();
                    unsafe {
                        if !stop_ev.is_null() && WaitForSingleObject(stop_ev, 15) == WAIT_OBJECT_0 {
                            break 'outer;
                        }
                    }
                }
                continue 'outer;
            }
        }

        let worker_raw: *mut c_void = if let Some(ref c) = child_opt {
            c.as_raw_handle() as *mut c_void
        } else if let Some(h) = adopted_handle {
            h.0
        } else {
            continue 'outer;
        };

        // Kernel-synchronized monitor loop for the active UI worker
        loop {
            pump_supervisor_messages();

            let shielding = SHIELD_ACTIVE.load(Ordering::Acquire);
            let mut handles = [stop_ev, worker_raw, ready_ev];
            let count: u32 = if shielding && !ready_ev.is_null() { 3 } else { 2 };

            let wait_res = unsafe {
                MsgWaitForMultipleObjects(count, handles.as_mut_ptr(), 0, 350, QS_ALLINPUT)
            };

            if wait_res == WAIT_OBJECT_0 {
                // StopEvent signaled: let worker exit gracefully (or terminate after 200ms)
                if let Some(mut c) = child_opt.take() {
                    unsafe {
                        if WaitForSingleObject(c.as_raw_handle() as *mut c_void, 200) != WAIT_OBJECT_0 {
                            let _ = c.kill();
                        }
                    }
                    let _ = c.wait();
                }
                if let Some(h) = adopted_handle.take() {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }
                break 'outer;
            } else if wait_res == WAIT_OBJECT_0 + 1 {
                // Worker process exited or crashed! Immediately re-arm Win-key shield (<0.1ms)
                SHIELD_ACTIVE.store(true, Ordering::Release);
                unsafe {
                    if !ready_ev.is_null() {
                        ResetEvent(ready_ev);
                    }
                }
                if let Some(mut c) = child_opt.take() {
                    let _ = c.wait();
                }
                if let Some(h) = adopted_handle.take() {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }

                // Check if exit was caused by --stop
                unsafe {
                    if !stop_ev.is_null() && WaitForSingleObject(stop_ev, 0) == WAIT_OBJECT_0 {
                        break 'outer;
                    }
                }

                // Keep native taskbar hidden and suppress any stray native Start menu
                taskbar_guard.ensure_hidden();
                if is_native_start_menu_foreground() {
                    dismiss_native_start_menu();
                    unsafe {
                        if !tap_ev.is_null() {
                            SetEvent(tap_ev);
                        }
                    }
                }

                // Crash-storm throttle: instant (~10ms) respawn for isolated crashes;
                // gentle 250ms throttle only if >5 crashes occur within 4 seconds
                let now = Instant::now();
                recent_crashes.retain(|t| now.duration_since(*t) < Duration::from_secs(4));
                recent_crashes.push(now);
                let delay_ms = if recent_crashes.len() > 5 { 250 } else { 10 };
                let respawn_at = Instant::now() + Duration::from_millis(delay_ms);
                while Instant::now() < respawn_at {
                    pump_supervisor_messages();
                    unsafe {
                        if !stop_ev.is_null() && WaitForSingleObject(stop_ev, 5) == WAIT_OBJECT_0 {
                            break 'outer;
                        }
                    }
                }
                break; // Respawn fresh worker immediately in 'outer
            } else if count == 3 && wait_res == WAIT_OBJECT_0 + 2 {
                // Worker finished creating UI & GestureHook! Hand off keyboard interception cleanly.
                SHIELD_ACTIVE.store(false, Ordering::Release);
            } else {
                // Wake on input message or 350ms heartbeat
                pump_supervisor_messages();
                if is_native_start_menu_foreground() {
                    dismiss_native_start_menu();
                    unsafe {
                        if !tap_ev.is_null() {
                            SetEvent(tap_ev);
                        }
                    }
                }
            }
        }
    }

    if !shield_hook.is_invalid() {
        unsafe {
            let _ = UnhookWindowsHookEx(shield_hook);
        }
    }
    taskbar_guard.restore();
    unsafe {
        if !stop_ev.is_null() {
            let _ = CloseHandle(HANDLE(stop_ev));
        }
        if !ready_ev.is_null() {
            let _ = CloseHandle(HANDLE(ready_ev));
        }
        if !tap_ev.is_null() {
            let _ = CloseHandle(HANDLE(tap_ev));
        }
    }
}

/// Synchronization bridge held by the `--worker` UI process to coordinate with `Supervisor`.
pub struct WorkerSync {
    stop_ev: *mut c_void,
    ready_ev: *mut c_void,
    tap_ev: *mut c_void,
}

impl WorkerSync {
    pub fn connect() -> Self {
        unsafe {
            let stop_ev = CreateEventW(
                std::ptr::null(),
                1,
                0,
                w!("Local\\WinNativeShell_StopEvent").as_ptr(),
            );
            let ready_ev = CreateEventW(
                std::ptr::null(),
                1,
                0,
                w!("Local\\WinNativeShell_WorkerReady").as_ptr(),
            );
            let tap_ev = CreateEventW(
                std::ptr::null(),
                1,
                0,
                w!("Local\\WinNativeShell_PendingWinTap").as_ptr(),
            );
            // Also try OpenEventW fallback if needed
            let ready_ev = if ready_ev.is_null() {
                OpenEventW(
                    EVENT_MODIFY_STATE | SYNCHRONIZE_ACCESS,
                    0,
                    w!("Local\\WinNativeShell_WorkerReady").as_ptr(),
                )
            } else {
                ready_ev
            };
            Self {
                stop_ev,
                ready_ev,
                tap_ev,
            }
        }
    }

    pub fn mark_ready(&self) {
        unsafe {
            if !self.ready_ev.is_null() {
                SetEvent(self.ready_ev);
            }
        }
    }

    pub fn should_stop(&self) -> bool {
        unsafe {
            !self.stop_ev.is_null() && WaitForSingleObject(self.stop_ev, 0) == WAIT_OBJECT_0
        }
    }

    pub fn take_pending_win_tap(&self) -> bool {
        unsafe {
            if !self.tap_ev.is_null() && WaitForSingleObject(self.tap_ev, 0) == WAIT_OBJECT_0 {
                ResetEvent(self.tap_ev);
                return true;
            }
        }
        false
    }

    /// Mutual self-healing: if the Supervisor process was ever terminated externally while
    /// this Worker is alive (and `--stop` was not requested), silently re-spawn Supervisor
    /// in `--adopt-pid` mode so two-layer watchdog protection stays unbroken.
    pub fn ensure_supervisor_alive(&self) {
        if self.should_stop() {
            return;
        }
        unsafe {
            let m = OpenMutexW(
                SYNCHRONIZE_ACCESS,
                0,
                w!("Local\\WinNativeShell_SupervisorMutex").as_ptr(),
            );
            if !m.is_null() {
                let _ = CloseHandle(HANDLE(m));
                return;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let pid_str = std::process::id().to_string();
            let _ = Command::new(exe)
                .args(["--adopt-pid", &pid_str])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }
}

impl Drop for WorkerSync {
    fn drop(&mut self) {
        unsafe {
            if !self.stop_ev.is_null() {
                let _ = CloseHandle(HANDLE(self.stop_ev));
            }
            if !self.ready_ev.is_null() {
                let _ = CloseHandle(HANDLE(self.ready_ev));
            }
            if !self.tap_ev.is_null() {
                let _ = CloseHandle(HANDLE(self.tap_ev));
            }
        }
    }
}
