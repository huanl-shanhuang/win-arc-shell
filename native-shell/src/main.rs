#![windows_subsystem = "windows"]

mod arc_dock;
mod autostart;
mod gesture_hook;
mod search_bar;
mod search_engine;
mod stage_manager;
mod system_controls;
mod taskbar;
mod touchpad;
mod tray_bar;
mod watchdog;

use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, POINT};
use windows::Win32::System::Threading::CreateMutexW;

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateWaitableTimerExW(
        lp_timer_attributes: *const std::ffi::c_void,
        lp_timer_name: *const u16,
        dw_flags: u32,
        dw_desired_access: u32,
    ) -> *mut std::ffi::c_void;
    fn SetWaitableTimer(
        h_timer: *mut std::ffi::c_void,
        lp_due_time: *const i64,
        l_period: i32,
        pfn_completion_routine: *const std::ffi::c_void,
        lp_arg_to_completion_routine: *mut std::ffi::c_void,
        f_resume: i32,
    ) -> i32;
    fn WaitForSingleObject(h_handle: *mut std::ffi::c_void, dw_milliseconds: u32) -> u32;
}

/// Sub-millisecond adaptive frame pacer using Win10/11 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`.
/// Bypasses Windows 11 Optimus/DRR `DwmFlush()` 60Hz throttling on GDI layered windows,
/// locking active animations & hover tracking to the monitor's true native refresh rate (e.g. 240Hz).
pub(crate) struct HighResFramePacer {
    timer: *mut std::ffi::c_void,
    next_deadline: Instant,
    was_active: bool,
}

impl HighResFramePacer {
    pub(crate) fn new() -> Self {
        const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
        const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
        let timer = unsafe {
            let t = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            if t.is_null() {
                CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), 0, TIMER_ALL_ACCESS)
            } else {
                t
            }
        };
        Self {
            timer,
            next_deadline: Instant::now(),
            was_active: false,
        }
    }

    pub(crate) fn pace(&mut self, frame_start: Instant, active: bool, refresh_hz: u32) {
        let hz = refresh_hz.clamp(60, 540) as u64;
        let interval = Duration::from_nanos(1_000_000_000 / hz);

        if active {
            let now = Instant::now();
            if !self.was_active {
                self.was_active = true;
                self.next_deadline = frame_start + interval;
            } else {
                self.next_deadline += interval;
                if self.next_deadline < now {
                    // Recover cleanly without burst catch-up if a single frame ever overran
                    self.next_deadline = now;
                }
            }

            let now = Instant::now();
            if self.next_deadline > now {
                let rem = self.next_deadline - now;
                let spin_margin = Duration::from_micros(420);
                if rem > spin_margin && !self.timer.is_null() {
                    let sleep_dur = rem - spin_margin;
                    let due_100ns = -((sleep_dur.as_nanos() / 100).max(1) as i64);
                    unsafe {
                        if SetWaitableTimer(
                            self.timer,
                            &due_100ns,
                            0,
                            std::ptr::null(),
                            std::ptr::null_mut(),
                            0,
                        ) != 0
                        {
                            let _ = WaitForSingleObject(self.timer, 20);
                        }
                    }
                }
                while Instant::now() < self.next_deadline {
                    std::hint::spin_loop();
                }
            }
        } else {
            self.was_active = false;
            // Pure kernel sleep (0.0% CPU, zero busy-spin) at 4ms cadence so corner/Win wakeup is <2ms!
            let elapsed = frame_start.elapsed();
            let idle_interval = Duration::from_millis(4);
            if elapsed < idle_interval {
                let wait_dur = idle_interval - elapsed;
                if !self.timer.is_null() {
                    let due_100ns = -((wait_dur.as_nanos() / 100).max(1) as i64);
                    unsafe {
                        if SetWaitableTimer(
                            self.timer,
                            &due_100ns,
                            0,
                            std::ptr::null(),
                            std::ptr::null_mut(),
                            0,
                        ) != 0
                        {
                            let _ = WaitForSingleObject(self.timer, 20);
                            return;
                        }
                    }
                }
                std::thread::sleep(wait_dur);
            }
        }
    }
}

impl Drop for HighResFramePacer {
    fn drop(&mut self) {
        if !self.timer.is_null() {
            unsafe {
                let _ = CloseHandle(HANDLE(self.timer));
            }
        }
    }
}
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetCursorPos, GetSystemMetrics, PeekMessageW, TranslateMessage, MSG,
    PM_REMOVE, SM_CYSCREEN, WM_QUIT,
};

use arc_dock::{ArcDock, CcQuickAction};
use gesture_hook::GestureHook;
use search_bar::SearchBar;
use stage_manager::{DesktopCorner, StageManager};
use system_controls::RadioController;
use taskbar::{
    build_dock_apps_from_running, dismiss_native_start_menu, dismiss_native_task_view,
    enumerate_dock_apps, enumerate_running_apps, is_foreground_fullscreen,
    is_native_start_menu_foreground, is_native_task_view_foreground, is_system_light_theme,
    query_display_refresh_hz, set_frosted_overlay_visible, show_desktop_native,
    start_frosted_prewarmer, TaskbarGuard,
};
use touchpad::TouchpadGestureHost;
use tray_bar::{is_native_popup_menu_open, TrayBar};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--install-autostart") {
        let _ = autostart::register_autostart();
        return;
    }
    if args.iter().any(|a| a == "--uninstall-autostart") {
        let _ = autostart::unregister_autostart();
        watchdog::signal_stop_all();
        return;
    }
    if args
        .iter()
        .any(|a| a == "--stop" || a == "--restore-native-shell")
    {
        watchdog::signal_stop_all();
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "--probe-touchpad") {
        let out_path = args
            .get(pos + 1)
            .map(|s| s.as_str())
            .unwrap_or("touchpad_probe.txt");
        let report = touchpad::probe_touchpad_devices();
        let _ = std::fs::write(out_path, report);
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "--adopt-pid") {
        let pid = args.get(pos + 1).and_then(|s| s.parse::<u32>().ok());
        watchdog::run_supervisor(pid);
        return;
    }
    if !args.iter().any(|a| a == "--worker") {
        watchdog::run_supervisor(None);
        return;
    }

    watchdog::install_crash_shield(true);

    let _single_instance_mutex = unsafe {
        let m = CreateMutexW(None, true, w!("Local\\WinNativeShell_SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        m
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        timeBeginPeriod(1);
    }

    let worker_sync = watchdog::WorkerSync::connect();
    let mut taskbar_guard = TaskbarGuard::new_persistent();
    let gesture_hook = GestureHook::install();
    let touchpad_host = TouchpadGestureHost::install();
    let mut dock = ArcDock::create();
    let mut search_bar = SearchBar::create();
    let mut tray_bar = TrayBar::create();
    let mut stage = StageManager::create();
    let mut desktop_corner = DesktopCorner::create();
    let radio_ctrl = RadioController::new();
    let rs0 = radio_ctrl.get_status();
    dock.sync_cc_status(rs0.wifi_on, rs0.bt_on, rs0.airplane_on);
    worker_sync.mark_ready();

    let own_hwnds = [
        dock.hwnd,
        search_bar.hwnd,
        tray_bar.hwnd,
        stage.rail_hwnd,
        stage.backdrop_hwnd,
        stage.zoom_hwnd,
        desktop_corner.hwnd,
    ];
    let mut last_slow_refresh = Instant::now() - Duration::from_secs(10);
    let mut last_fs_check = Instant::now() - Duration::from_secs(10);
    let mut last_taskview_intercept = Instant::now() - Duration::from_secs(10);
    let mut fullscreen = is_foreground_fullscreen();
    let mut light_theme = is_system_light_theme();
    start_frosted_prewarmer(light_theme);
    let mut refresh_hz = query_display_refresh_hz();
    let mut frame_pacer = HighResFramePacer::new();
    let mut prev_lbutton = false;
    let mut prev_rbutton = false;
    let mut prev_esc = false;

    let mut msg = MSG::default();
    'main_loop: loop {
        let frame_start = Instant::now();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'main_loop;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if last_fs_check.elapsed() >= Duration::from_millis(120) {
            if worker_sync.should_stop() {
                break 'main_loop;
            }
            fullscreen = is_foreground_fullscreen();
            last_fs_check = Instant::now();
        }

        // 1. Intercept explicit Win+Tab or Precision Touchpad 3-finger swipe up (never blocked by frameless apps!)
        let toggle_stage = gesture_hook.take_toggle_request()
            || touchpad_host.take_three_finger_up_request();
        if toggle_stage {
            if dock.state != arc_dock::DockState::Closed {
                dock.state = arc_dock::DockState::Closing;
            }
            search_bar.clear_and_hide();
            tray_bar.hide();
            let running = enumerate_running_apps(&own_hwnds);
            stage.update_apps(&running, light_theme);
            stage.toggle_modal();
        }
        if touchpad_host.take_three_finger_down_request() {
            if stage.is_visible() {
                stage.close();
            } else {
                let running = enumerate_running_apps(&own_hwnds);
                show_desktop_native(&running);
            }
        }

        // 1b. Intercept solo Win key tap (or pending Win tap captured by Supervisor during boot/recovery)
        //     OR suppress native Windows 11 Start Menu if it ever attempted to surface -> open Arc Dock!
        let start_photobomb = !fullscreen && is_native_start_menu_foreground();
        if start_photobomb {
            dismiss_native_start_menu();
        }
        if gesture_hook.take_win_tap_request()
            || worker_sync.take_pending_win_tap()
            || start_photobomb
        {
            if stage.is_modal_visible() {
                stage.close();
            } else if stage.is_visible() && !stage.pinned {
                stage.close();
            }
            if dock.state == arc_dock::DockState::Closed
                || dock.state == arc_dock::DockState::Closing
            {
                let rs = radio_ctrl.get_status();
                dock.sync_cc_status(rs.wifi_on, rs.bt_on, rs.airplane_on);
                if dock.items.is_empty() {
                    let dock_apps = enumerate_dock_apps(&own_hwnds);
                    dock.update_apps(&dock_apps, light_theme);
                }
                dock.prepare_open();
                search_bar.focus_and_open();
            } else {
                dock.state = arc_dock::DockState::Closing;
                search_bar.clear_and_hide();
                tray_bar.hide();
            }
        }

        // 2. Fallback watcher: if Windows 11 3-finger swipe up opens native Task View directly
        // via Shell COM, immediately dismiss it and spring open our iPadOS Stage Manager!
        if !fullscreen
            && last_taskview_intercept.elapsed() >= Duration::from_millis(500)
            && is_native_task_view_foreground()
        {
            last_taskview_intercept = Instant::now();
            dismiss_native_task_view();
            if dock.state != arc_dock::DockState::Closed {
                dock.state = arc_dock::DockState::Closing;
            }
            search_bar.clear_and_hide();
            tray_bar.hide();
            let running = enumerate_running_apps(&own_hwnds);
            stage.update_apps(&running, light_theme);
            stage.open_modal();
        }

        // Periodic app list refresh (every 650ms, deferred while animating; single EnumWindows pass!)
        let animating = stage.is_animating() || dock.is_animating();
        if !animating && last_slow_refresh.elapsed() >= Duration::from_millis(650) {
            worker_sync.ensure_supervisor_alive();
            light_theme = is_system_light_theme();
            refresh_hz = query_display_refresh_hz();
            taskbar_guard.ensure_hidden();
            let rs = radio_ctrl.get_status();
            dock.sync_cc_status(rs.wifi_on, rs.bt_on, rs.airplane_on);
            let running_apps = enumerate_running_apps(&own_hwnds);
            let dock_apps = build_dock_apps_from_running(&running_apps);
            dock.update_apps(&dock_apps, light_theme);
            stage.update_apps(&running_apps, light_theme);
            last_slow_refresh = Instant::now();
        }

        // Suppress ArcDock bottom-left hover only while full-screen Stage Manager Modal is active;
        // keep ArcDock open while Search Bar, Tray Bar, or a native #32768 menu is active.
        let stage_modal = stage.is_modal_visible();
        let native_menu_open = is_native_popup_menu_open();
        let keep_dock_open = search_bar.is_engaged() || tray_bar.is_engaged() || native_menu_open;
        dock.tick(fullscreen || stage_modal, keep_dock_open);
        if dock.state == arc_dock::DockState::Closing && search_bar.visible && !search_bar.has_ime_composition() {
            search_bar.release_for_close();
            tray_bar.close_popup();
        }
        let dock_active = dock.state == arc_dock::DockState::Opening
            || dock.state == arc_dock::DockState::Open;
        if dock_active && !stage.pinned && stage.is_visible() && !stage_modal {
            // Dismiss hover EdgePeek cleanly when user opens ArcDock from bottom-left
            stage.close();
        }
        search_bar.tick(
            dock.progress,
            dock.panel_radius,
            dock_active,
            light_theme,
            fullscreen || stage_modal,
        );
        tray_bar.tick(
            dock.progress,
            search_bar.right_edge(),
            dock_active,
            light_theme,
            fullscreen || stage_modal,
        );
        if search_bar.should_close_dock || tray_bar.should_close_dock {
            search_bar.should_close_dock = false;
            tray_bar.should_close_dock = false;
            if dock.state != arc_dock::DockState::Closed {
                dock.state = arc_dock::DockState::Closing;
            }
        }
        // Handle Wi-Fi & Bluetooth quick-action buttons inside ArcDock's inner hub
        if let Some(action) = dock.take_cc_action() {
            match action {
                CcQuickAction::ToggleWifi => {
                    radio_ctrl.set_wifi(dock.cc_wifi_on);
                }
                CcQuickAction::ToggleBluetooth => {
                    radio_ctrl.set_bluetooth(dock.cc_bt_on);
                }
                CcQuickAction::ToggleAirplane => {
                    radio_ctrl.set_airplane(dock.cc_airplane_on);
                }
            }
        }
        stage.tick(fullscreen);
        desktop_corner.tick(fullscreen, light_theme);
        if desktop_corner.take_click() {
            if stage.is_visible() {
                stage.close();
            }
            if dock.state != arc_dock::DockState::Closed {
                dock.state = arc_dock::DockState::Closing;
            }
            search_bar.clear_and_hide();
            tray_bar.hide();
            let running = enumerate_running_apps(&own_hwnds);
            show_desktop_native(&running);
            prev_lbutton = true;
        }
        let (stage_ate_left, stage_ate_right) = stage.drain_queued_clicks();
        let (dock_ate_down, dock_ate_up) = dock.drain_queued_mouse();
        if dock_ate_down {
            tray_bar.close_popup();
        }
        let queued_left_consumed = stage_ate_left || dock_ate_down || dock_ate_up;
        if stage_ate_left || dock_ate_down {
            prev_lbutton = true;
        }
        if dock_ate_up {
            prev_lbutton = false;
        }
        if stage_ate_right {
            prev_rbutton = true;
        }

        // Edge-triggered mouse handling for our layered windows
        let lbutton = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        if !queued_left_consumed {
            if lbutton {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                if !prev_lbutton {
                    if stage.is_modal_visible() {
                        let _ = stage.handle_left_click(pt.x, pt.y);
                    } else if tray_bar.contains_point(pt.x, pt.y) {
                        let _ = tray_bar.handle_mouse_down(pt.x, pt.y);
                    } else if search_bar.contains_point(pt.x, pt.y) {
                        tray_bar.close_popup();
                        let _ = search_bar.handle_left_click(pt.x, pt.y);
                    } else {
                        let mut handled = false;
                        let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
                        let win_size = (dock.panel_radius + 24.0).ceil() as i32;
                        let win_top = sh - win_size;
                        let in_dock_box = (dock.state == arc_dock::DockState::Open
                            || dock.state == arc_dock::DockState::Opening)
                            && pt.x >= 0
                            && pt.x <= win_size
                            && pt.y >= win_top
                            && pt.y <= sh
                            && ((pt.x as f64).hypot((sh - pt.y) as f64) <= dock.panel_radius + 10.0);
                        if in_dock_box {
                            tray_bar.close_popup();
                            dock.handle_mouse_down(pt.x, pt.y - win_top);
                            handled = true;
                        } else if stage.is_visible() && stage.handle_left_click(pt.x, pt.y) {
                            handled = true;
                        }
                        if !handled
                            && (dock.state == arc_dock::DockState::Open
                                || dock.state == arc_dock::DockState::Opening)
                        {
                            if native_menu_open {
                                // Let user interact with Windows' native #32768 popup menu without closing dock
                            } else if tray_bar.has_popup() {
                                tray_bar.close_popup();
                            } else {
                                dock.state = arc_dock::DockState::Closing;
                                search_bar.clear_and_hide();
                                tray_bar.hide();
                            }
                        }
                    }
                } else if tray_bar.slider_drag != tray_bar::SliderDrag::None {
                    tray_bar.update_slider_drag(pt.x);
                }
            } else if prev_lbutton {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                tray_bar.handle_mouse_up(pt.x, pt.y);
                if dock.has_pressed() {
                    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
                    let win_size = (dock.panel_radius + 24.0).ceil() as i32;
                    let win_top = sh - win_size;
                    dock.handle_mouse_up(pt.x, pt.y - win_top);
                }
            }
            prev_lbutton = lbutton;
        }

        // Right-click: Stage Manager minimizes window; Search Bar opens file location in Explorer
        let rbutton = unsafe { (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        if !stage_ate_right {
            if rbutton && !prev_rbutton {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                if stage.is_modal_visible() {
                    let _ = stage.handle_right_click(pt.x, pt.y);
                } else if tray_bar.contains_point(pt.x, pt.y) {
                    let _ = tray_bar.handle_right_click(pt.x, pt.y);
                } else if search_bar.contains_point(pt.x, pt.y) {
                    let _ = search_bar.handle_right_click(pt.x, pt.y);
                } else if stage.is_visible() {
                    let _ = stage.handle_right_click(pt.x, pt.y);
                }
            }
            prev_rbutton = rbutton;
        }

        let esc = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 };
        if esc
            && !prev_esc
            && !search_bar.has_ime_composition()
            && last_taskview_intercept.elapsed() >= Duration::from_millis(260)
        {
            if stage.is_visible() {
                stage.close();
            }
            if tray_bar.has_popup() {
                tray_bar.close_popup();
            } else {
                if search_bar.visible {
                    search_bar.clear_and_hide();
                }
                if tray_bar.visible {
                    tray_bar.hide();
                }
                if dock.state != arc_dock::DockState::Closed {
                    dock.state = arc_dock::DockState::Closing;
                }
            }
        }
        prev_esc = esc;

        // Adaptive high-refresh pacing (60 / 120 / 144 / 165 / 240 / 360 Hz):
        // Runs at full native monitor refresh rate whenever any shell UI is visible or animating,
        // and drops to 0% CPU kernel sleep when completely closed.
        let any_overlay_visible = dock_active
            || dock.state == arc_dock::DockState::Closing
            || dock.is_animating()
            || stage.is_visible()
            || stage.is_animating()
            || search_bar.visible
            || tray_bar.visible;
        set_frosted_overlay_visible(any_overlay_visible);
        frame_pacer.pace(frame_start, any_overlay_visible, refresh_hz);
    }

    unsafe {
        timeEndPeriod(1);
    }
}
