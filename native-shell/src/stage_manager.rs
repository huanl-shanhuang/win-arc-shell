use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY,
    DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, GdiFlush, GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HBITMAP, HDC, HGDIOBJ, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DrawIconEx, GetCursorPos, GetSystemMetrics, GetWindowRect,
    RegisterClassW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    CS_HREDRAW, CS_VREDRAW, DI_NORMAL, HWND_TOPMOST, LWA_ALPHA, MA_NOACTIVATE, SM_CXSCREEN,
    SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNA, ULW_ALPHA,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const BAR_H: i32 = 0;
use crate::system_controls::trigger_start_menu;
use crate::taskbar::{
    activate_window, close_window, force_foreground_window, inspect_launch_target,
    minimize_window, park_window_offscreen, show_desktop_native, unpark_and_focus_window,
    LaunchTargetKind, RunningApp, ThumbFrame, ThumbnailCache,
};

pub const RAIL_W: i32 = 318;
const CARD_W: f64 = 216.0;
const CARD_H: f64 = 132.0;
const CARD_LEFT_BASE: f64 = 24.0;
const TOP_PAD: f64 = 26.0;
const BOTTOM_BAR_H: f64 = 66.0;
const EDGE_TRIGGER_X: i32 = 4;
const LEAVE_DELAY_MS: u128 = 260;

static WHEEL_DELTA_ACCUM: AtomicI32 = AtomicI32::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StageState {
    Closed,
    Opening,
    Open,
    Closing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenMode {
    /// Opened via 3-finger swipe up / Win+Tab: shows soft full-screen backdrop scrim & click-outside dismiss.
    Modal,
    /// Opened via left-edge hover: sleek auto-hide left rail without dimming the main workspace.
    EdgePeek,
    /// Pinned permanently to the left edge like iPadOS Stage Manager.
    Pinned,
}

#[derive(Clone)]
struct CardSlot {
    app: RunningApp,
    hover_t: f64,
    /// Current computed geometry (rail-local coords)
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    taper: f64,
    close_cx: f64,
    close_cy: f64,
    min_cx: f64,
    min_cy: f64,
}

const SPRITE_PAD_L: i32 = 10;
const SPRITE_PAD_T: i32 = 10;
const SPRITE_W: i32 = 266;
const SPRITE_H: i32 = 176;

struct DibSurface {
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
    theme_tag: Option<bool>,
}

impl DibSurface {
    fn empty() -> Self {
        Self {
            mem_dc: HDC::default(),
            hbmp: HBITMAP::default(),
            old_bmp: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
            theme_tag: None,
        }
    }

    fn ensure(&mut self, w: i32, h: i32) -> bool {
        if self.w == w && self.h == h && !self.bits.is_null() {
            return false;
        }
        self.release();
        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .unwrap_or_default();
            if hbmp.is_invalid() || bits.is_null() {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return false;
            }
            let old_bmp = SelectObject(mem_dc, hbmp);
            ReleaseDC(None, screen_dc);
            self.mem_dc = mem_dc;
            self.hbmp = hbmp;
            self.old_bmp = old_bmp;
            self.bits = bits as *mut u32;
            self.w = w;
            self.h = h;
            self.theme_tag = None;
            true
        }
    }

    unsafe fn pixels_mut(&mut self) -> &mut [u32] {
        std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize)
    }

    fn clear_zero(&mut self) {
        if !self.bits.is_null() {
            unsafe {
                std::ptr::write_bytes(self.bits as *mut u8, 0, (self.w * self.h * 4) as usize);
            }
        }
    }

    fn release(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_bmp.is_invalid() {
                    SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(self.hbmp);
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
        self.mem_dc = HDC::default();
        self.hbmp = HBITMAP::default();
        self.old_bmp = HGDIOBJ::default();
        self.bits = std::ptr::null_mut();
        self.w = 0;
        self.h = 0;
        self.theme_tag = None;
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct CardSpriteKey {
    hwnd: isize,
    hover_q: u8,
    is_fg: bool,
    light_theme: bool,
    thumb_ptr: usize,
    name_hash: u64,
}

struct CardSprite {
    key: CardSpriteKey,
    pixels: Vec<u32>,
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

enum DeferredReveal {
    RestoreAndFocus(HWND),
    UnparkAndFocus { hwnd: HWND, raw_pos: (i32, i32) },
    FocusOnly(HWND),
    AlreadyRevealed,
}

impl DeferredReveal {
    fn execute(&mut self) {
        match std::mem::replace(self, DeferredReveal::AlreadyRevealed) {
            DeferredReveal::RestoreAndFocus(hwnd) => activate_window(hwnd),
            DeferredReveal::UnparkAndFocus { hwnd, raw_pos } => {
                unpark_and_focus_window(hwnd, raw_pos.0, raw_pos.1);
            }
            DeferredReveal::FocusOnly(hwnd) => force_foreground_window(hwnd),
            DeferredReveal::AlreadyRevealed => {}
        }
    }
}

struct ZoomLaunch {
    src_rect: (f64, f64, f64, f64),
    dst_rect: (f64, f64, f64, f64),
    src_crop: RECT,
    is_full_bleed: bool,
    dwm_thumb: isize,
    reveal: DeferredReveal,
    started: Instant,
    landed_at: Option<Instant>,
}

static STAGE_CLICK_QUEUE: OnceLock<Mutex<Vec<(i32, i32, bool)>>> = OnceLock::new();

fn push_stage_click(hwnd: HWND, lparam: LPARAM, is_right: bool) {
    let cx = (lparam.0 & 0xFFFF) as i16 as i32;
    let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let mut wr = RECT::default();
    let (sx, sy) = unsafe {
        if GetWindowRect(hwnd, &mut wr).is_ok() {
            (wr.left + cx, wr.top + cy)
        } else {
            (cx, cy)
        }
    };
    if let Ok(mut q) = STAGE_CLICK_QUEUE.get_or_init(|| Mutex::new(Vec::new())).lock() {
        q.push((sx, sy, is_right));
    }
}

pub struct StageManager {
    pub backdrop_hwnd: HWND,
    pub rail_hwnd: HWND,
    pub zoom_hwnd: HWND,
    pub state: StageState,
    pub mode: OpenMode,
    pub pinned: bool,
    pub progress: f64,
    pub velocity: f64,
    pub light_theme: bool,
    pub screen_w: i32,
    pub screen_h: i32,

    slots: Vec<CardSlot>,
    hovered_idx: Option<usize>,
    scroll_y: f64,
    scroll_target: f64,
    max_scroll: f64,
    leave_started: Option<Instant>,
    thumbs: ThumbnailCache,
    dirty: bool,
    last_thumb_tick: Instant,
    last_tick: Instant,
    last_cursor: POINT,
    backdrop_last_alpha: u8,
    backdrop_surf: DibSurface,
    rail_surf: DibSurface,
    sprite_scratch: DibSurface,
    card_sprites: HashMap<isize, CardSprite>,
    zoom_launch: Option<ZoomLaunch>,
}

impl StageManager {
    pub fn create() -> Self {
        unsafe {
            let rail_cls = w!("WinNativeShell_iPadStageRail");
            let back_cls = w!("WinNativeShell_iPadStageBackdrop");
            let zoom_cls = w!("WinNativeShell_iPadStageZoom");

            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(rail_wnd_proc),
                lpszClassName: rail_cls,
                ..Default::default()
            });
            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(backdrop_wnd_proc),
                lpszClassName: back_cls,
                ..Default::default()
            });
            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(zoom_wnd_proc),
                hbrBackground: CreateSolidBrush(COLORREF(0x00201B18)),
                lpszClassName: zoom_cls,
                ..Default::default()
            });

            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let rail_h = (screen_h - BAR_H).max(300);

            let backdrop_hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                back_cls,
                w!("StageBackdrop"),
                WS_POPUP,
                0,
                BAR_H,
                screen_w,
                rail_h,
                None,
                None,
                None,
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            let rail_hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                rail_cls,
                w!("iPadStageManager"),
                WS_POPUP,
                0,
                BAR_H,
                RAIL_W,
                rail_h,
                None,
                None,
                None,
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            let zoom_hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                zoom_cls,
                w!("StageZoomProxy"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));
            if !zoom_hwnd.is_invalid() {
                let _ = SetLayeredWindowAttributes(zoom_hwnd, COLORREF(0), 255, LWA_ALPHA);
                let corner_pref = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    zoom_hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &corner_pref as *const _ as *const std::ffi::c_void,
                    std::mem::size_of_val(&corner_pref) as u32,
                );
            }

            Self {
                backdrop_hwnd,
                rail_hwnd,
                zoom_hwnd,
                state: StageState::Closed,
                mode: OpenMode::Modal,
                pinned: false,
                progress: 0.0,
                velocity: 0.0,
                light_theme: false,
                screen_w,
                screen_h,
                slots: Vec::new(),
                hovered_idx: None,
                scroll_y: 0.0,
                scroll_target: 0.0,
                max_scroll: 0.0,
                leave_started: None,
                thumbs: ThumbnailCache::start(),
                dirty: true,
                last_thumb_tick: Instant::now(),
                last_tick: Instant::now(),
                last_cursor: POINT { x: -1, y: -1 },
                backdrop_last_alpha: 0,
                backdrop_surf: DibSurface::empty(),
                rail_surf: DibSurface::empty(),
                sprite_scratch: DibSurface::empty(),
                card_sprites: HashMap::new(),
                zoom_launch: None,
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.state != StageState::Closed || self.progress > 0.01
    }

    /// True only when Stage Manager is in full-screen Modal view (Win+Tab / 3-finger swipe).
    /// EdgePeek and Pinned left rails should NOT block ArcDock, SearchBar, or TrayBar.
    pub fn is_modal_visible(&self) -> bool {
        self.mode == OpenMode::Modal && self.is_visible()
    }

    pub fn is_animating(&self) -> bool {
        self.zoom_launch.is_some()
            || self.state == StageState::Opening
            || self.state == StageState::Closing
            || (self.scroll_target - self.scroll_y).abs() > 0.4
            || self.slots.iter().enumerate().any(|(i, s)| {
                let target = if self.hovered_idx == Some(i) { 1.0 } else { 0.0 };
                (s.hover_t - target).abs() > 0.01
            })
    }

    /// Triggered by 3-finger swipe up / Win+Tab.
    pub fn toggle_modal(&mut self) {
        if self.pinned {
            // In pinned mode, Win+Tab / 3-finger swipe toggles modal backdrop focus & refreshes thumbnails
            if self.mode == OpenMode::Modal {
                self.mode = OpenMode::Pinned;
                self.hide_backdrop();
            } else {
                self.mode = OpenMode::Modal;
                self.request_thumb_refresh();
            }
            self.dirty = true;
            return;
        }
        match self.state {
            StageState::Open | StageState::Opening => {
                if self.mode == OpenMode::EdgePeek {
                    self.mode = OpenMode::Modal;
                    self.dirty = true;
                } else {
                    self.close();
                }
            }
            StageState::Closed | StageState::Closing => {
                self.open_modal();
            }
        }
    }

    pub fn open_modal(&mut self) {
        self.mode = OpenMode::Modal;
        self.state = StageState::Opening;
        self.leave_started = None;
        self.request_thumb_refresh();
        self.dirty = true;
    }

    pub fn close(&mut self) {
        if self.pinned {
            if self.mode == OpenMode::Modal {
                self.mode = OpenMode::Pinned;
                self.hide_backdrop();
                self.dirty = true;
            }
            return;
        }
        if self.state != StageState::Closed {
            self.state = StageState::Closing;
            self.leave_started = None;
            self.dirty = true;
        }
    }

    pub fn request_thumb_refresh(&self) {
        let apps: Vec<RunningApp> = self.slots.iter().map(|s| s.app.clone()).collect();
        self.thumbs.update_targets(&apps, true);
    }

    pub fn update_apps(&mut self, apps: &[RunningApp], light_theme: bool) {
        let theme_changed = self.light_theme != light_theme;
        self.light_theme = light_theme;

        // Preserve smooth hover_t values across list refreshes by matching HWND
        let mut new_slots = Vec::with_capacity(apps.len());
        let mut list_changed = apps.len() != self.slots.len();
        for (i, app) in apps.iter().enumerate() {
            let prev_hover = self
                .slots
                .iter()
                .find(|s| s.app.hwnd == app.hwnd)
                .map(|s| s.hover_t)
                .unwrap_or(0.0);
            if !list_changed {
                if let Some(old) = self.slots.get(i) {
                    if old.app.hwnd != app.hwnd
                        || old.app.is_foreground != app.is_foreground
                        || old.app.title != app.title
                        || old.app.is_minimized != app.is_minimized
                    {
                        list_changed = true;
                    }
                }
            }
            new_slots.push(CardSlot {
                app: app.clone(),
                hover_t: prev_hover,
                x: CARD_LEFT_BASE,
                y: TOP_PAD,
                w: CARD_W,
                h: CARD_H,
                taper: 0.11,
                close_cx: 0.0,
                close_cy: 0.0,
                min_cx: 0.0,
                min_cy: 0.0,
            });
        }
        self.slots = new_slots;
        self.thumbs.update_targets(apps, false);

        let live_hwnds: HashSet<isize> = apps.iter().map(|a| a.hwnd.0 as isize).collect();
        self.card_sprites.retain(|k, _| live_hwnds.contains(k));

        if theme_changed || list_changed {
            self.dirty = true;
        }
    }

    pub fn tick(&mut self, fullscreen: bool) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().clamp(0.0005, 0.025);
        self.last_tick = now;
        let step_60 = dt * 60.0;

        // Always advance any in-flight GPU window transition even after the rail has closed!
        if self.zoom_launch.is_some() {
            self.render_zoom_launch();
        }

        // Only suppress passive hover EdgePeek/Pinned during fullscreen apps; never kill
        // an explicit Modal Stage Manager opened by 3-finger swipe up or Win+Tab!
        if fullscreen && self.mode != OpenMode::Modal {
            if self.state != StageState::Closed || self.progress > 0.0 {
                self.state = StageState::Closed;
                self.progress = 0.0;
                self.velocity = 0.0;
                self.hide_windows();
            }
            return;
        }

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            self.screen_w = GetSystemMetrics(SM_CXSCREEN);
            self.screen_h = GetSystemMetrics(SM_CYSCREEN);
        }

        let rail_h = (self.screen_h - BAR_H).max(300);
        let in_rail = pt.x >= 0 && pt.x <= RAIL_W && pt.y >= BAR_H && pt.y <= self.screen_h;

        // Edge-peek auto-open / auto-hide when not pinned and not modal
        if !self.pinned {
            match self.state {
                StageState::Closed => {
                    if pt.x <= EDGE_TRIGGER_X
                        && pt.y > BAR_H + 40
                        && pt.y < self.screen_h - 140
                    {
                        self.mode = OpenMode::EdgePeek;
                        self.state = StageState::Opening;
                        self.leave_started = None;
                        self.request_thumb_refresh();
                        self.dirty = true;
                    }
                }
                StageState::Opening | StageState::Open => {
                    if self.mode == OpenMode::EdgePeek {
                        if !in_rail {
                            if let Some(t) = self.leave_started {
                                if t.elapsed().as_millis() >= LEAVE_DELAY_MS {
                                    self.state = StageState::Closing;
                                    self.leave_started = None;
                                }
                            } else {
                                self.leave_started = Some(Instant::now());
                            }
                        } else {
                            self.leave_started = None;
                        }
                    }
                }
                StageState::Closing => {
                    if pt.x <= 24 && pt.y > BAR_H {
                        self.state = StageState::Opening;
                        self.leave_started = None;
                    }
                }
            }
        } else if self.state == StageState::Closed || self.state == StageState::Closing {
            self.state = StageState::Opening;
        }

        // Consume wheel scrolling over the rail
        let wheel = WHEEL_DELTA_ACCUM.swap(0, Ordering::SeqCst);
        if wheel != 0 && self.is_visible() && in_rail {
            self.scroll_target = (self.scroll_target - (wheel as f64) * 0.45).clamp(0.0, self.max_scroll);
            self.dirty = true;
        }

        // Smooth scroll interpolation (dt-normalized)
        let scroll_alpha = 1.0 - (1.0 - 0.28f64).powf(step_60);
        if (self.scroll_target - self.scroll_y).abs() > 0.3 {
            self.scroll_y += (self.scroll_target - self.scroll_y) * scroll_alpha;
            self.dirty = true;
        } else {
            self.scroll_y = self.scroll_target;
        }

        // Critically-damped-like dt-normalized spring animation for open/close progress
        let target = match self.state {
            StageState::Opening | StageState::Open => 1.0,
            StageState::Closing | StageState::Closed => 0.0,
        };

        let mut animating = false;
        if (self.progress - target).abs() > 0.0006 || self.velocity.abs() > 0.0006 {
            // Sub-step at 120Hz+ for unconditional stability & buttery 240Hz motion
            let sub_steps = (step_60 * 2.0).ceil().clamp(1.0, 6.0) as usize;
            let sub_dt = step_60 / (sub_steps as f64);
            let stiffness = 0.30;
            let damping = 0.72f64.powf(sub_dt);
            for _ in 0..sub_steps {
                let force = (target - self.progress) * stiffness * sub_dt;
                self.velocity = (self.velocity + force) * damping;
                self.progress = (self.progress + self.velocity * sub_dt).clamp(0.0, 1.035);
            }
            animating = true;
            self.dirty = true;

            if (self.progress - target).abs() < 0.0006 && self.velocity.abs() < 0.0006 {
                self.progress = target;
                self.velocity = 0.0;
                if target >= 1.0 {
                    self.state = StageState::Open;
                } else {
                    self.state = StageState::Closed;
                    self.hide_windows();
                    return;
                }
            }
        }

        if !self.is_visible() {
            return;
        }

        // Compute card geometry & update hover springs
        self.layout_cards(rail_h);

        let local_x = pt.x as f64;
        let local_y = (pt.y - BAR_H) as f64;
        let cursor_moved = (pt.x - self.last_cursor.x).abs() >= 1
            || (pt.y - self.last_cursor.y).abs() >= 1;
        self.last_cursor = pt;

        let mut new_hover: Option<usize> = self.hovered_idx;
        if !in_rail || self.state == StageState::Closing {
            new_hover = None;
        } else if cursor_moved || new_hover.is_none() {
            new_hover = None;
            // Sticky check: if cursor is still inside currently hovered card (with 4px hysteresis),
            // keep it hovered so neighbor fan-out never causes boundary ping-pong jitter.
            if let Some(hi) = self.hovered_idx {
                if let Some(slot) = self.slots.get(hi) {
                    if local_x >= slot.x - 6.0
                        && local_x <= slot.x + slot.w + 8.0
                        && local_y >= slot.y - 4.0
                        && local_y <= slot.y + slot.h + 4.0
                    {
                        new_hover = Some(hi);
                    }
                }
            }
            if new_hover.is_none() {
                for i in (0..self.slots.len()).rev() {
                    if point_in_slot(local_x, local_y, &self.slots[i]) {
                        new_hover = Some(i);
                        break;
                    }
                }
            }
        }
        if new_hover != self.hovered_idx {
            self.hovered_idx = new_hover;
            self.dirty = true;
        }

        let hover_alpha = (1.0 - (-18.0 * dt).exp()).clamp(0.0, 1.0);
        for (i, slot) in self.slots.iter_mut().enumerate() {
            let ht = if self.hovered_idx == Some(i) { 1.0 } else { 0.0 };
            if (slot.hover_t - ht).abs() > 0.004 {
                slot.hover_t += (ht - slot.hover_t) * hover_alpha;
                self.dirty = true;
            } else if slot.hover_t != ht {
                slot.hover_t = ht;
                self.dirty = true;
            }
        }

        // Periodically repaint live thumbnails while visible (~450ms)
        if self.last_thumb_tick.elapsed().as_millis() >= 450 {
            self.last_thumb_tick = Instant::now();
            self.dirty = true;
        }

        // Recompute layout with updated hover_t so neighbor fan-out is silky smooth
        if self.dirty || animating {
            self.layout_cards(rail_h);
            self.render_backdrop(rail_h);
            self.render_rail(rail_h);
            self.dirty = false;
        }
    }

    /// Process all clicks captured directly in `rail_wnd_proc` and `backdrop_wnd_proc` so fast
    /// 1-3ms laptop touchpad taps never slip between frames.
    pub fn drain_queued_clicks(&mut self) -> (bool, bool) {
        let mut had_left = false;
        let mut had_right = false;
        let events: Vec<(i32, i32, bool)> = STAGE_CLICK_QUEUE
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for (sx, sy, is_right) in events {
            if is_right {
                had_right = true;
                let _ = self.handle_right_click(sx, sy);
            } else {
                had_left = true;
                let _ = self.handle_left_click(sx, sy);
            }
        }
        (had_left, had_right)
    }

    fn finish_zoom_immediately(&mut self) {
        if let Some(mut z) = self.zoom_launch.take() {
            z.reveal.execute();
            unsafe {
                let _ = DwmUnregisterThumbnail(z.dwm_thumb);
                let _ = ShowWindow(self.zoom_hwnd, SW_HIDE);
            }
        }
    }

    /// Returns true if the click was consumed by the Stage Manager (rail or modal backdrop).
    pub fn handle_left_click(&mut self, screen_x: i32, screen_y: i32) -> bool {
        if !self.is_visible() || screen_y < BAR_H {
            return false;
        }

        let rail_h = (self.screen_h - BAR_H).max(300);
        let lx = screen_x as f64;
        let ly = (screen_y - BAR_H) as f64;

        // 1. Check bottom sleek Liquid Glass capsule bar
        let pill_y = (rail_h as f64) - 54.0;
        let pill_h = 38.0;
        let pill_x = 20.0;
        let pill_w = 226.0;
        if lx >= pill_x && lx <= pill_x + pill_w && ly >= pill_y && ly <= pill_y + pill_h {
            let third = pill_w / 3.0;
            if lx < pill_x + third {
                // Start menu
                self.close();
                trigger_start_menu();
            } else if lx < pill_x + third * 2.0 {
                // Show Desktop (minimize all apps)
                let apps: Vec<RunningApp> = self.slots.iter().map(|s| s.app.clone()).collect();
                show_desktop_native(&apps);
                self.close();
            } else {
                // Toggle Pin on left side
                self.pinned = !self.pinned;
                if self.pinned {
                    self.mode = OpenMode::Pinned;
                    self.hide_backdrop();
                } else {
                    self.mode = OpenMode::EdgePeek;
                }
                self.dirty = true;
            }
            return true;
        }

        // 2. Check glass cards (hovered card first, then reverse Z order)
        let mut check_order: Vec<usize> = (0..self.slots.len()).rev().collect();
        if let Some(hi) = self.hovered_idx {
            if let Some(pos) = check_order.iter().position(|&idx| idx == hi) {
                check_order.remove(pos);
                check_order.insert(0, hi);
            }
        }

        for idx in check_order {
            let slot = self.slots[idx].clone();
            if !point_in_slot(lx, ly, &slot) {
                continue;
            }

            // Close button (top-right red pill)
            if slot.hover_t > 0.25 {
                let d_close = (lx - slot.close_cx).hypot(ly - slot.close_cy);
                if d_close <= 14.0 {
                    close_window(slot.app.hwnd);
                    self.slots.remove(idx);
                    self.hovered_idx = None;
                    self.dirty = true;
                    return true;
                }
                // Minimize button (next to close pill)
                let d_min = (lx - slot.min_cx).hypot(ly - slot.min_cy);
                if d_min <= 14.0 {
                    minimize_window(slot.app.hwnd);
                    self.dirty = true;
                    return true;
                }
            }

            // Activate clicked app with zero-duplicate GPU DWM flight!
            let src_rect = (
                slot.x,
                BAR_H as f64 + slot.y,
                slot.w,
                slot.h,
            );
            let target_hwnd = slot.app.hwnd;
            self.finish_zoom_immediately();

            let collapse_stage = |s: &mut Self| {
                if !s.pinned {
                    s.close();
                } else if s.mode == OpenMode::Modal {
                    s.mode = OpenMode::Pinned;
                    s.hide_backdrop();
                    s.dirty = true;
                }
            };

            match inspect_launch_target(target_hwnd) {
                LaunchTargetKind::AlreadyFront => {
                    activate_window(target_hwnd);
                    collapse_stage(self);
                }
                kind => {
                    let (dst_rect, crop_insets, mut reveal, park_now) = match kind {
                        LaunchTargetKind::Minimized {
                            dst_rect,
                            crop_insets,
                        } => (
                            dst_rect,
                            crop_insets,
                            DeferredReveal::RestoreAndFocus(target_hwnd),
                            false,
                        ),
                        LaunchTargetKind::BackgroundFloating {
                            dst_rect,
                            raw_pos,
                            crop_insets,
                        } => (
                            dst_rect,
                            crop_insets,
                            DeferredReveal::UnparkAndFocus {
                                hwnd: target_hwnd,
                                raw_pos,
                            },
                            true,
                        ),
                        LaunchTargetKind::BackgroundMaximized {
                            dst_rect,
                            crop_insets,
                        } => (
                            dst_rect,
                            crop_insets,
                            DeferredReveal::FocusOnly(target_hwnd),
                            false,
                        ),
                        LaunchTargetKind::AlreadyFront => unreachable!(),
                    };

                    let registered = if !self.zoom_hwnd.is_invalid() {
                        unsafe {
                            DwmRegisterThumbnail(self.zoom_hwnd, target_hwnd)
                                .ok()
                                .and_then(|ht| {
                                    match DwmQueryThumbnailSourceSize(ht) {
                                        Ok(sz) if sz.cx > 180 && sz.cy > 100 => Some((ht, sz)),
                                        _ => {
                                            let _ = DwmUnregisterThumbnail(ht);
                                            None
                                        }
                                    }
                                })
                        }
                    } else {
                        None
                    };

                    if let Some((ht, sz)) = registered {
                        if park_now {
                            park_window_offscreen(target_hwnd);
                        }
                        let (mut cl, mut ct, mut cr, mut cb) = crop_insets;
                        // Auto-reconcile invisible DWM resize borders if cached minimized texture differs
                        let excess_w = sz.cx - (dst_rect.2.round() as i32);
                        let excess_h = sz.cy - (dst_rect.3.round() as i32);
                        if cl == 0 && cr == 0 && (10..=24).contains(&excess_w) {
                            cl = excess_w / 2;
                            cr = excess_w - cl;
                            if (5..=24).contains(&excess_h) {
                                cb = excess_h.min(12);
                                ct = (excess_h - cb).max(0);
                            }
                        }
                        let src_crop = RECT {
                            left: cl.clamp(0, sz.cx / 4),
                            top: ct.clamp(0, sz.cy / 4),
                            right: (sz.cx - cr).max(cl + 1),
                            bottom: (sz.cy - cb).max(ct + 1),
                        };
                        let is_full_bleed = dst_rect.2 >= (self.screen_w - 20) as f64
                            && dst_rect.3 >= (self.screen_h - 64) as f64;
                        unsafe {
                            let corner_pref = DWMWCP_ROUND;
                            let _ = DwmSetWindowAttribute(
                                self.zoom_hwnd,
                                DWMWA_WINDOW_CORNER_PREFERENCE,
                                &corner_pref as *const _ as *const std::ffi::c_void,
                                std::mem::size_of_val(&corner_pref) as u32,
                            );
                        }
                        self.zoom_launch = Some(ZoomLaunch {
                            src_rect,
                            dst_rect,
                            src_crop,
                            is_full_bleed,
                            dwm_thumb: ht,
                            reveal,
                            started: Instant::now(),
                            landed_at: None,
                        });
                        collapse_stage(self);
                        self.render_zoom_launch();
                    } else {
                        reveal.execute();
                        collapse_stage(self);
                    }
                }
            }
            return true;
        }

        // 3. If in Modal mode (opened via 3-finger swipe up / Win+Tab), clicking outside dismisses
        if self.mode == OpenMode::Modal {
            self.close();
            return true;
        }

        false
    }

    /// Right-click a card to minimize it cleanly.
    pub fn handle_right_click(&mut self, screen_x: i32, screen_y: i32) -> bool {
        if !self.is_visible() || screen_x > RAIL_W || screen_y < BAR_H {
            return false;
        }
        let lx = screen_x as f64;
        let ly = (screen_y - BAR_H) as f64;
        for i in (0..self.slots.len()).rev() {
            if point_in_slot(lx, ly, &self.slots[i]) {
                minimize_window(self.slots[i].app.hwnd);
                self.dirty = true;
                return true;
            }
        }
        false
    }

    fn layout_cards(&mut self, rail_h: i32) {
        let n = self.slots.len();
        let avail_h = (rail_h as f64 - TOP_PAD - BOTTOM_BAR_H).max(160.0);
        if n == 0 {
            self.max_scroll = 0.0;
            self.scroll_y = 0.0;
            self.scroll_target = 0.0;
            return;
        }

        // Choose natural pitch: spacious when <= 4 cards, gracefully overlapping/stacked when >= 5!
        let ideal_pitch = CARD_H + 18.0;
        let min_stacked_pitch = 94.0;
        let pitch = if n == 1 {
            ideal_pitch
        } else {
            let needed = (avail_h - CARD_H) / ((n - 1) as f64);
            needed.clamp(min_stacked_pitch, ideal_pitch)
        };

        let total_h = CARD_H + ((n - 1) as f64) * pitch;
        self.max_scroll = (total_h - avail_h).max(0.0);
        self.scroll_target = self.scroll_target.clamp(0.0, self.max_scroll);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);

        let base_top = if total_h < avail_h {
            TOP_PAD + (avail_h - total_h) * 0.45
        } else {
            TOP_PAD - self.scroll_y
        };

        // Slide-in spring offset from the left edge (staggered per card for lush Apple feel!)
        let p = self.progress.clamp(0.0, 1.04);
        let hovered_index = self.hovered_idx;
        let hovered_strength = hovered_index
            .and_then(|hi| self.slots.get(hi))
            .map(|s| s.hover_t)
            .unwrap_or(0.0);

        for i in 0..n {
            let stagger = (i as f64) * 0.045;
            let card_p = ((p - stagger) / (1.0 - stagger).max(0.4)).clamp(0.0, 1.04);
            let slide_x = -(CARD_W + 64.0) * (1.0 - card_p);

            let ht = self.slots[i].hover_t;
            let scale = 1.0 + 0.065 * ht;
            let cw = CARD_W * scale;
            let ch = CARD_H * scale;

            // Fan neighbors apart smoothly when another card is hovered
            let mut fan_y = 0.0;
            if let Some(hi) = hovered_index {
                if i < hi {
                    fan_y = -11.0 * hovered_strength;
                } else if i > hi {
                    fan_y = 15.0 * hovered_strength;
                }
            }

            // Slight graceful horizontal arc on the stack (middle cards sit slightly closer to edge)
            let arc_x = if n > 1 {
                let norm = (i as f64) / ((n - 1) as f64) * 2.0 - 1.0;
                (1.0 - norm * norm) * 6.0
            } else {
                0.0
            };

            let x = CARD_LEFT_BASE + arc_x + slide_x + 16.0 * ht;
            let y = base_top + (i as f64) * pitch + fan_y - (ch - CARD_H) * 0.5;
            let taper = 0.115 * (1.0 - 0.72 * ht);

            // Top-right button positions (accounting for right-edge perspective taper!)
            let right_top_y = y + ch * taper;
            let close_cx = x + cw - 16.0;
            let close_cy = right_top_y + 15.0;
            let min_cx = close_cx - 28.0;
            let min_cy = right_top_y + 15.0;

            let slot = &mut self.slots[i];
            slot.x = x;
            slot.y = y;
            slot.w = cw;
            slot.h = ch;
            slot.taper = taper;
            slot.close_cx = close_cx;
            slot.close_cy = close_cy;
            slot.min_cx = min_cx;
            slot.min_cy = min_cy;
        }
    }

    fn hide_backdrop(&mut self) {
        unsafe {
            let _ = ShowWindow(self.backdrop_hwnd, SW_HIDE);
        }
        self.backdrop_last_alpha = 0;
    }

    fn hide_windows(&mut self) {
        unsafe {
            let _ = ShowWindow(self.rail_hwnd, SW_HIDE);
            let _ = ShowWindow(self.backdrop_hwnd, SW_HIDE);
        }
        self.backdrop_last_alpha = 0;
    }

    fn render_zoom_launch(&mut self) {
        const FLIGHT_SECS: f64 = 0.20;
        const DISSOLVE_SECS: f64 = 0.036;

        let mut should_finish = false;
        if let Some(zoom) = self.zoom_launch.as_mut() {
            if let Some(landed_t0) = zoom.landed_at {
                // Phase 2: Real window is already restored/focused directly underneath at dst_rect;
                // dissolve proxy smoothly over ~36ms so handoff is completely invisible.
                let dt_land = landed_t0.elapsed().as_secs_f64();
                if dt_land >= DISSOLVE_SECS {
                    should_finish = true;
                } else {
                    let fade = 1.0 - (dt_land / DISSOLVE_SECS).clamp(0.0, 1.0);
                    let alpha = (255.0 * fade).round().clamp(0.0, 255.0) as u8;
                    unsafe {
                        let _ = SetLayeredWindowAttributes(
                            self.zoom_hwnd,
                            COLORREF(0),
                            alpha,
                            LWA_ALPHA,
                        );
                    }
                }
            } else {
                // Phase 1: Pure GPU DWM flight from left card to exact destination window bounds (0 CPU pixels!)
                let t = (zoom.started.elapsed().as_secs_f64() / FLIGHT_SECS).clamp(0.0, 1.0);
                let inv = 1.0 - t;
                let ease = 1.0 - inv * inv * inv;

                // Subtle 3D hinge swing-out from left stack (15 deg -> 0 deg)
                let rot_rad = (15.0f64 * (1.0 - ease)).to_radians();
                let persp_w = rot_rad.cos();

                let base_x = zoom.src_rect.0 + (zoom.dst_rect.0 - zoom.src_rect.0) * ease;
                let base_y = zoom.src_rect.1 + (zoom.dst_rect.1 - zoom.src_rect.1) * ease;
                let base_w = zoom.src_rect.2 + (zoom.dst_rect.2 - zoom.src_rect.2) * ease;
                let base_h = zoom.src_rect.3 + (zoom.dst_rect.3 - zoom.src_rect.3) * ease;

                let cw = (base_w * persp_w).round().max(1.0) as i32;
                let ch = base_h.round().max(1.0) as i32;
                let cx = (base_x + (base_w - cw as f64) * 0.30).round() as i32;
                let cy = base_y.round() as i32;

                unsafe {
                    if t >= 0.94 && zoom.is_full_bleed {
                        let corner_pref = DWMWCP_DONOTROUND;
                        let _ = DwmSetWindowAttribute(
                            self.zoom_hwnd,
                            DWMWA_WINDOW_CORNER_PREFERENCE,
                            &corner_pref as *const _ as *const std::ffi::c_void,
                            std::mem::size_of_val(&corner_pref) as u32,
                        );
                    }
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION
                            | DWM_TNP_RECTSOURCE
                            | DWM_TNP_OPACITY
                            | DWM_TNP_VISIBLE,
                        rcDestination: RECT {
                            left: 0,
                            top: 0,
                            right: cw,
                            bottom: ch,
                        },
                        rcSource: zoom.src_crop,
                        opacity: 255,
                        fVisible: true.into(),
                        ..Default::default()
                    };
                    let _ = DwmUpdateThumbnailProperties(zoom.dwm_thumb, &props);
                    let _ = SetLayeredWindowAttributes(self.zoom_hwnd, COLORREF(0), 255, LWA_ALPHA);
                    let _ = SetWindowPos(
                        self.zoom_hwnd,
                        HWND_TOPMOST,
                        cx,
                        cy,
                        cw,
                        ch,
                        SWP_NOACTIVATE,
                    );
                    let _ = ShowWindow(self.zoom_hwnd, SW_SHOWNA);
                }

                if t >= 1.0 {
                    // Landed at exact pixel bounds: reveal real window underneath BEFORE hiding proxy!
                    zoom.reveal.execute();
                    zoom.landed_at = Some(Instant::now());
                }
            }
        }

        if should_finish {
            self.finish_zoom_immediately();
        }
    }

    fn render_backdrop(&mut self, rail_h: i32) {
        if self.mode != OpenMode::Modal {
            if self.backdrop_last_alpha != 0 {
                self.hide_backdrop();
            }
            return;
        }

        let cur_a = (255.0 * self.progress.clamp(0.0, 1.0)).round() as u8;
        if cur_a == self.backdrop_last_alpha && cur_a > 0 {
            return;
        }
        self.backdrop_last_alpha = cur_a;

        if cur_a == 0 {
            self.hide_backdrop();
            return;
        }

        let w = self.screen_w.max(1);
        let h = rail_h.max(1);
        let size_changed = self.backdrop_surf.ensure(w, h);
        let theme_changed = self.backdrop_surf.theme_tag != Some(self.light_theme);

        unsafe {
            // Render the full-opacity vignette ONCE into the cached surface; animate via SourceConstantAlpha!
            if size_changed || theme_changed {
                let (br, bg, bb, base_a, vig_boost) = if self.light_theme {
                    (238u32, 242u32, 250u32, 44.0, 46.0)
                } else {
                    (14u32, 16u32, 24u32, 78.0, 62.0)
                };
                let mut row = vec![0u32; w as usize];
                let vig_w = (RAIL_W as f64) * 1.45;
                for x in 0..w {
                    let t = (1.0 - (x as f64) / vig_w).clamp(0.0, 1.0);
                    let a = (base_a + t * t * vig_boost).min(165.0) as u32;
                    let r = (br * a) / 255;
                    let g = (bg * a) / 255;
                    let b = (bb * a) / 255;
                    row[x as usize] = (a << 24) | (r << 16) | (g << 8) | b;
                }
                let px = unsafe { self.backdrop_surf.pixels_mut() };
                for y in 0..h {
                    let off = (y * w) as usize;
                    px[off..off + w as usize].copy_from_slice(&row);
                }
                self.backdrop_surf.theme_tag = Some(self.light_theme);
            }

            let screen_dc = GetDC(None);
            let pt_dst = POINT { x: 0, y: BAR_H };
            let sz = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: cur_a,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = ShowWindow(self.backdrop_hwnd, SW_SHOWNA);
            let _ = UpdateLayeredWindow(
                self.backdrop_hwnd,
                screen_dc,
                Some(&pt_dst),
                Some(&sz),
                self.backdrop_surf.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(None, screen_dc);
        }
    }

    fn render_rail(&mut self, rail_h: i32) {
        let w = RAIL_W;
        let h = rail_h.max(1);
        self.rail_surf.ensure(w, h);
        self.sprite_scratch.ensure(SPRITE_W, SPRITE_H);
        if self.rail_surf.bits.is_null() || self.sprite_scratch.bits.is_null() {
            return;
        }

        // Build draw order: non-hovered bottom-to-top, hovered card LAST so it pops forward cleanly!
        let mut draw_order: Vec<usize> = (0..self.slots.len()).collect();
        if let Some(hi) = self.hovered_idx {
            if let Some(pos) = draw_order.iter().position(|&idx| idx == hi) {
                draw_order.remove(pos);
                draw_order.push(hi);
            }
        }

        // Collect thumbnails up front
        let thumbs: Vec<Option<Arc<ThumbFrame>>> = self
            .slots
            .iter()
            .map(|s| self.thumbs.get(s.app.hwnd))
            .collect();

        // Pre-populate / update cached per-card sprites for any visible card whose state changed
        let light = self.light_theme;
        for &idx in &draw_order {
            let slot = &self.slots[idx];
            if slot.y + slot.h < -30.0 || slot.y > (h as f64 - BOTTOM_BAR_H + 18.0) {
                continue;
            }
            let thumb_opt = thumbs[idx].as_deref();
            let thumb_ptr = thumb_opt.map(|t| t as *const ThumbFrame as usize).unwrap_or(0);
            let key = CardSpriteKey {
                hwnd: slot.app.hwnd.0 as isize,
                hover_q: 0,
                is_fg: slot.app.is_foreground,
                light_theme: light,
                thumb_ptr,
                name_hash: hash_str(&slot.app.app_name),
            };

            let needs_rebuild = match self.card_sprites.get(&key.hwnd) {
                Some(cached) => cached.key != key,
                None => true,
            };

            if needs_rebuild {
                let cw = CARD_W;
                let ch = CARD_H;
                let taper = 0.095;
                let sx = SPRITE_PAD_L as f64;
                let sy = SPRITE_PAD_T as f64;
                let right_top_y = sy + ch * taper;
                let close_cx = sx + cw - 16.0;
                let close_cy = right_top_y + 15.0;
                let min_cx = close_cx - 28.0;
                let min_cy = right_top_y + 15.0;

                let local_slot = CardSlot {
                    app: slot.app.clone(),
                    hover_t: 0.0,
                    x: sx,
                    y: sy,
                    w: cw,
                    h: ch,
                    taper,
                    close_cx,
                    close_cy,
                    min_cx,
                    min_cy,
                };

                self.sprite_scratch.clear_zero();
                unsafe {
                    let sprite_dc = self.sprite_scratch.mem_dc;
                    let spx = self.sprite_scratch.pixels_mut();
                    draw_stage_card_pixels(spx, SPRITE_W, SPRITE_H, &local_slot, thumb_opt, light);
                    draw_stage_card_overlays(
                        spx,
                        sprite_dc,
                        SPRITE_W,
                        SPRITE_H,
                        &local_slot,
                        thumb_opt.is_some(),
                        light,
                    );
                    let pixels = spx.to_vec();
                    self.card_sprites.insert(key.hwnd, CardSprite { key, pixels });
                }
            }
        }

        self.rail_surf.clear_zero();
        unsafe {
            let mem_dc = self.rail_surf.mem_dc;
            let px = self.rail_surf.pixels_mut();

            if self.slots.is_empty() {
                let p = self.progress.clamp(0.0, 1.0);
                let ex = (24.0 - 260.0 * (1.0 - p)) as i32;
                let ey = (h / 2 - 70).max(40);
                draw_glass_pill(px, w, h, ex, ey, 212, 92, 22.0, light, false);
                draw_text_gdi(
                    px,
                    w,
                    h,
                    mem_dc,
                    "暂无运行中的窗口",
                    ex,
                    ey + 18,
                    212,
                    28,
                    15,
                    true,
                    light,
                    DT_CENTER,
                );
                draw_text_gdi(
                    px,
                    w,
                    h,
                    mem_dc,
                    "打开应用后会以玻璃卡片堆叠于此",
                    ex,
                    ey + 48,
                    212,
                    24,
                    12,
                    false,
                    light,
                    DT_CENTER,
                );
            } else {
                // Fast premultiplied sprite blitting at animated (x, y) positions!
                for &idx in &draw_order {
                    let slot = &self.slots[idx];
                    if slot.y + slot.h < -30.0 || slot.y > (h as f64 - BOTTOM_BAR_H + 18.0) {
                        continue;
                    }
                    let key_hwnd = slot.app.hwnd.0 as isize;
                    if let Some(sprite) = self.card_sprites.get(&key_hwnd) {
                        if slot.hover_t <= 0.005 {
                            let dst_x = slot.x.round() as i32 - SPRITE_PAD_L;
                            let dst_y = slot.y.round() as i32 - SPRITE_PAD_T;
                            blit_sprite_premul(px, w, h, &sprite.pixels, SPRITE_W, SPRITE_H, dst_x, dst_y);
                        } else {
                            let scale = 1.0 + 0.065 * slot.hover_t;
                            blit_sprite_scaled_premul(
                                px,
                                w,
                                h,
                                &sprite.pixels,
                                SPRITE_W,
                                SPRITE_H,
                                slot.x - (SPRITE_PAD_L as f64) * scale,
                                slot.y - (SPRITE_PAD_T as f64) * scale,
                                scale,
                            );
                            if slot.hover_t > 0.15 {
                                draw_hover_action_pills(
                                    px,
                                    w,
                                    h,
                                    slot.close_cx,
                                    slot.close_cy,
                                    slot.min_cx,
                                    slot.min_cy,
                                    slot.hover_t,
                                    light,
                                );
                            }
                        }
                    }
                }
            }

            // Subtle left glass scroll indicator when scrollable
            if self.max_scroll > 1.0 {
                let track_top = TOP_PAD as i32;
                let track_h = (h as f64 - TOP_PAD - BOTTOM_BAR_H).max(60.0) as i32;
                let ratio = (self.scroll_y / self.max_scroll).clamp(0.0, 1.0);
                let thumb_h = (track_h / 4).clamp(32, 96);
                let thumb_y = track_top + (((track_h - thumb_h) as f64) * ratio) as i32;
                let bar_col = if light { 0x6618181B } else { 0x66FFFFFF };
                fill_rounded_rect(px, w, h, 8, thumb_y, 4, thumb_h, 2.0, bar_col);
            }

            // Bottom Liquid Glass Action Capsule (Start | Desktop | Pin)
            let p = self.progress.clamp(0.0, 1.0);
            let pill_x = (20.0 - 260.0 * (1.0 - p)).round() as i32;
            let pill_y = h - 54;
            let pill_w = 226;
            let pill_h = 38;
            draw_glass_pill(px, w, h, pill_x, pill_y, pill_w, pill_h, 19.0, light, self.pinned);
            let div_col = if light { 0x22000000 } else { 0x28FFFFFF };
            let third = pill_w / 3;
            fill_rounded_rect(px, w, h, pill_x + third, pill_y + 9, 1, 20, 0.5, div_col);
            fill_rounded_rect(px, w, h, pill_x + third * 2, pill_y + 9, 1, 20, 0.5, div_col);
            if self.pinned {
                fill_rounded_rect(
                    px,
                    w,
                    h,
                    pill_x + third * 2 + 4,
                    pill_y + 4,
                    third - 8,
                    pill_h - 8,
                    15.0,
                    0xCC0A84FF,
                );
            }

            draw_text_gdi(
                px,
                w,
                h,
                mem_dc,
                "❖ 开始",
                pill_x,
                pill_y,
                third,
                pill_h,
                13,
                true,
                light,
                DT_CENTER,
            );
            draw_text_gdi(
                px,
                w,
                h,
                mem_dc,
                "桌面",
                pill_x + third,
                pill_y,
                third,
                pill_h,
                13,
                false,
                light,
                DT_CENTER,
            );
            draw_text_gdi(
                px,
                w,
                h,
                mem_dc,
                if self.pinned { "已固定" } else { "固定" },
                pill_x + third * 2,
                pill_y,
                third,
                pill_h,
                13,
                self.pinned,
                if self.pinned { false } else { light },
                DT_CENTER,
            );

            let screen_dc = GetDC(None);
            let pt_dst = POINT { x: 0, y: BAR_H };
            let sz = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = ShowWindow(self.rail_hwnd, SW_SHOWNA);
            let _ = UpdateLayeredWindow(
                self.rail_hwnd,
                screen_dc,
                Some(&pt_dst),
                Some(&sz),
                mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if self.mode == OpenMode::Modal {
                let _ = SetWindowPos(
                    self.rail_hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = SetWindowPos(
                    self.backdrop_hwnd,
                    self.rail_hwnd,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            ReleaseDC(None, screen_dc);
        }
    }
}

#[inline]
fn blit_sprite_scaled_premul(
    dst: &mut [u32],
    dst_w: i32,
    dst_h: i32,
    src: &[u32],
    src_w: i32,
    src_h: i32,
    dst_x: f64,
    dst_y: f64,
    scale: f64,
) {
    let out_w = ((src_w as f64) * scale).ceil() as i32;
    let out_h = ((src_h as f64) * scale).ceil() as i32;
    let x0 = (dst_x.floor() as i32).max(0);
    let y0 = (dst_y.floor() as i32).max(0);
    let x1 = ((dst_x as i32) + out_w + 1).min(dst_w);
    let y1 = ((dst_y as i32) + out_h + 1).min(dst_h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let inv_s = 1.0 / scale.max(0.01);
    let max_sx = src_w - 2;
    let max_sy = src_h - 2;

    for dy in y0..y1 {
        let sy_f = ((dy as f64) - dst_y) * inv_s;
        if sy_f < 0.0 || sy_f >= (src_h - 1) as f64 {
            continue;
        }
        let sy0 = (sy_f.floor() as i32).clamp(0, max_sy);
        let fy = (sy_f - sy0 as f64).clamp(0.0, 1.0);
        let fy_q = (fy * 256.0) as u32;
        let ify_q = 256 - fy_q;
        let srow0 = (sy0 * src_w) as usize;
        let srow1 = ((sy0 + 1) * src_w) as usize;
        let drow = (dy * dst_w) as usize;

        for dx in x0..x1 {
            let sx_f = ((dx as f64) - dst_x) * inv_s;
            if sx_f < 0.0 || sx_f >= (src_w - 1) as f64 {
                continue;
            }
            let sx0 = (sx_f.floor() as i32).clamp(0, max_sx);
            let fx = (sx_f - sx0 as f64).clamp(0.0, 1.0);
            let fx_q = (fx * 256.0) as u32;
            let ifx_q = 256 - fx_q;

            let p00 = src[srow0 + sx0 as usize];
            let p10 = src[srow0 + sx0 as usize + 1];
            let p01 = src[srow1 + sx0 as usize];
            let p11 = src[srow1 + sx0 as usize + 1];
            if (p00 | p10 | p01 | p11) >> 24 == 0 {
                continue;
            }

            let w00 = (ifx_q * ify_q) >> 8;
            let w10 = (fx_q * ify_q) >> 8;
            let w01 = (ifx_q * fy_q) >> 8;
            let w11 = (fx_q * fy_q) >> 8;

            let sa = (((p00 >> 24) * w00
                + (p10 >> 24) * w10
                + (p01 >> 24) * w01
                + (p11 >> 24) * w11)
                >> 8)
                .min(255);
            if sa == 0 {
                continue;
            }
            let sr = ((((p00 >> 16) & 0xFF) * w00
                + ((p10 >> 16) & 0xFF) * w10
                + ((p01 >> 16) & 0xFF) * w01
                + ((p11 >> 16) & 0xFF) * w11)
                >> 8)
                .min(255);
            let sg = ((((p00 >> 8) & 0xFF) * w00
                + ((p10 >> 8) & 0xFF) * w10
                + ((p01 >> 8) & 0xFF) * w01
                + ((p11 >> 8) & 0xFF) * w11)
                >> 8)
                .min(255);
            let sb = (((p00 & 0xFF) * w00
                + (p10 & 0xFF) * w10
                + (p01 & 0xFF) * w01
                + (p11 & 0xFF) * w11)
                >> 8)
                .min(255);

            let idx = drow + dx as usize;
            let s = (sa << 24) | (sr << 16) | (sg << 8) | sb;
            if sa == 255 || dst[idx] == 0 {
                dst[idx] = s;
                continue;
            }
            let d = dst[idx];
            let inv = 255 - sa;
            let oa = (sa + ((d >> 24) * inv) / 255).min(255);
            let or = (sr + (((d >> 16) & 0xFF) * inv) / 255).min(255);
            let og = (sg + (((d >> 8) & 0xFF) * inv) / 255).min(255);
            let ob = (sb + ((d & 0xFF) * inv) / 255).min(255);
            dst[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
        }
    }
}

fn draw_hover_action_pills(
    px: &mut [u32],
    w: i32,
    h: i32,
    close_cx: f64,
    close_cy: f64,
    min_cx: f64,
    min_cy: f64,
    hover_t: f64,
    light: bool,
) {
    let alpha = ((hover_t.clamp(0.0, 1.0)) * 235.0) as u32;
    let r = 11;
    let cx = close_cx.round() as i32;
    let cy = close_cy.round() as i32;
    fill_rounded_rect(
        px,
        w,
        h,
        cx - r,
        cy - r,
        r * 2,
        r * 2,
        r as f64,
        (alpha << 24) | 0x00FF3B30,
    );
    // Crisp anti-aliased white '×' glyph
    for dy in -4i32..=4 {
        for dx in -4i32..=4 {
            let d = ((dx - dy).abs()).min((dx + dy).abs());
            if d <= 1 {
                let gx = cx + dx;
                let gy = cy + dy;
                if gx >= 0 && gx < w && gy >= 0 && gy < h {
                    let ga = if d == 0 { alpha } else { alpha / 2 };
                    let idx = (gy * w + gx) as usize;
                    let dst = px[idx];
                    let inv = 255 - ga;
                    let oa = (ga + ((dst >> 24) * inv) / 255).min(255);
                    let or = (ga + (((dst >> 16) & 0xFF) * inv) / 255).min(255);
                    let og = (ga + (((dst >> 8) & 0xFF) * inv) / 255).min(255);
                    let ob = (ga + ((dst & 0xFF) * inv) / 255).min(255);
                    px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                }
            }
        }
    }

    let mx = min_cx.round() as i32;
    let my = min_cy.round() as i32;
    let min_bg = if light { 0x00E4E4EA } else { 0x002C2E38 };
    fill_rounded_rect(
        px,
        w,
        h,
        mx - r,
        my - r,
        r * 2,
        r * 2,
        r as f64,
        (alpha << 24) | min_bg,
    );
    let fg_val = if light { 28u32 } else { 245u32 };
    let fg_pre = (fg_val * alpha) / 255;
    for dx in -4..=4 {
        for dy in 0..=1 {
            let gx = mx + dx;
            let gy = my + dy;
            if gx >= 0 && gx < w && gy >= 0 && gy < h {
                let idx = (gy * w + gx) as usize;
                let dst = px[idx];
                let inv = 255 - alpha;
                let oa = (alpha + ((dst >> 24) * inv) / 255).min(255);
                let or = (fg_pre + (((dst >> 16) & 0xFF) * inv) / 255).min(255);
                let og = (fg_pre + (((dst >> 8) & 0xFF) * inv) / 255).min(255);
                let ob = (fg_pre + ((dst & 0xFF) * inv) / 255).min(255);
                px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
            }
        }
    }
}

#[inline]
fn blit_sprite_premul(
    dst: &mut [u32],
    dst_w: i32,
    dst_h: i32,
    src: &[u32],
    src_w: i32,
    src_h: i32,
    dx: i32,
    dy: i32,
) {
    let sy0 = (-dy).max(0);
    let sy1 = (dst_h - dy).min(src_h);
    if sy1 <= sy0 {
        return;
    }
    let sx0 = (-dx).max(0);
    let sx1 = (dst_w - dx).min(src_w);
    if sx1 <= sx0 {
        return;
    }

    for sy in sy0..sy1 {
        let srow = (sy * src_w) as usize;
        let drow = ((dy + sy) * dst_w + dx) as usize;
        for sx in sx0..sx1 {
            let s = src[srow + sx as usize];
            let sa = s >> 24;
            if sa == 0 {
                continue;
            }
            let idx = drow + sx as usize;
            if sa == 255 {
                dst[idx] = s;
                continue;
            }
            let d = dst[idx];
            if d == 0 {
                dst[idx] = s;
                continue;
            }
            let inv = 255 - sa;
            let da = d >> 24;
            let oa = (sa + (da * inv) / 255).min(255);
            let sr = (s >> 16) & 0xFF;
            let sg = (s >> 8) & 0xFF;
            let sb = s & 0xFF;
            let dr = (d >> 16) & 0xFF;
            let dg = (d >> 8) & 0xFF;
            let db = d & 0xFF;
            let or = (sr + (dr * inv) / 255).min(255);
            let og = (sg + (dg * inv) / 255).min(255);
            let ob = (sb + (db * inv) / 255).min(255);
            dst[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
        }
    }
}

fn point_in_slot(x: f64, y: f64, slot: &CardSlot) -> bool {
    x >= slot.x - 6.0 && x <= slot.x + slot.w + 8.0 && y >= slot.y - 4.0 && y <= slot.y + slot.h + 6.0
}

// ============================================================================
// Apple iPadOS Stage Manager 3D Perspective Liquid Glass Card Renderer
// ============================================================================

fn draw_stage_card_pixels(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    slot: &CardSlot,
    thumb: Option<&ThumbFrame>,
    light: bool,
) {
    let cw = slot.w;
    let ch = slot.h;
    let taper = slot.taper;
    let ht = slot.hover_t;
    let is_fg = slot.app.is_foreground;

    // 0. Draw subtle stacked back-card glass edge peeking behind top-right (iPadOS deck illusion!)
    draw_perspective_card_shell(
        px,
        buf_w,
        buf_h,
        slot.x + 8.0 - 3.0 * ht,
        slot.y - 5.0 - 2.0 * ht,
        cw * 0.96,
        ch * 0.94,
        taper + 0.015,
        17.0,
        light,
        true,
        false,
        0.0,
        None,
        slot.app.accent_rgb,
    );

    // 1. Draw main foreground 3D perspective Liquid Glass card with live window thumbnail
    draw_perspective_card_shell(
        px,
        buf_w,
        buf_h,
        slot.x,
        slot.y,
        cw,
        ch,
        taper,
        18.0,
        light,
        false,
        is_fg,
        ht,
        thumb,
        slot.app.accent_rgb,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_perspective_card_shell(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    ox: f64,
    oy: f64,
    cw: f64,
    ch: f64,
    taper: f64,
    radius: f64,
    light: bool,
    is_back_deck: bool,
    is_fg: bool,
    hover_t: f64,
    thumb: Option<&ThumbFrame>,
    accent_rgb: (u8, u8, u8),
) {
    let pad_shadow = if is_back_deck { 8.0 } else { 20.0 };
    let x0 = ((ox - 8.0).floor() as i32).max(0);
    let y0 = ((oy - 8.0).floor() as i32).max(0);
    let x1 = ((ox + cw + pad_shadow).ceil() as i32).min(buf_w);
    let y1 = ((oy + ch + pad_shadow).ceil() as i32).min(buf_h);

    let half_w = cw * 0.5;
    let half_h_base = ch * 0.5;
    let cy_center = oy + half_h_base;

    let inner_pad = 6.5;
    let inner_r = (radius - inner_pad * 0.85).max(8.0);
    let inner_w = cw - inner_pad * 2.0;
    let inner_h = ch - inner_pad * 2.0;
    let inner_hw = inner_w * 0.5;
    let inner_hh = inner_h * 0.5;

    let (ar, ag, ab) = (accent_rgb.0 as f64, accent_rgb.1 as f64, accent_rgb.2 as f64);

    for py in y0..y1 {
        let fy = py as f64;
        let row_off = (py * buf_w) as usize;
        for px_x in x0..x1 {
            let fx = px_x as f64;

            // Projective-like horizontal coordinate u in [0..1]
            let u = (fx - ox) / cw;

            // Soft layered drop shadow (only for main card)
            if !is_back_deck {
                let su = (fx - (ox + 5.0 + 3.0 * hover_t)) / cw;
                if su > -0.14 && su < 1.14 {
                    let s_scale = (1.0 - 2.0 * taper * su.clamp(0.0, 1.0)).max(0.2);
                    let s_hh = half_h_base * s_scale;
                    let sv = 0.5 + (fy - (cy_center + 8.0 + 4.0 * hover_t)) / (2.0 * s_hh);
                    let slx = su * cw - half_w;
                    let sly = sv * ch - half_h_base;
                    let sd = sd_rounded_box(slx, sly, half_w, half_h_base, radius);
                    if sd > -2.0 && sd < 18.0 {
                        let falloff = (1.0 - (sd.max(0.0) / 18.0)).powi(2);
                        let sa = (falloff * (if light { 54.0 } else { 112.0 }) * (1.0 + 0.25 * hover_t)) as u32;
                        if sa > 0 {
                            let idx = row_off + px_x as usize;
                            px[idx] = blend_px(px[idx], sa << 24);
                        }
                    }
                }
            }

            if u < -0.02 || u > 1.02 {
                continue;
            }
            let v_scale = (1.0 - 2.0 * taper * u.clamp(0.0, 1.0)).max(0.25);
            let local_hh = half_h_base * v_scale;
            let v = 0.5 + (fy - cy_center) / (2.0 * local_hh);
            if v < -0.04 || v > 1.04 {
                continue;
            }

            let lx = u * cw;
            let ly = v * ch;
            let d = sd_rounded_box(lx - half_w, ly - half_h_base, half_w, half_h_base, radius);
            if d > 0.75 {
                continue;
            }
            let cov = (0.75 - d).clamp(0.0, 1.0);
            let idx = row_off + px_x as usize;

            if is_back_deck {
                // Subtle frosted back-deck glass card
                let (r, g, b, base_a) = if light {
                    (244u32, 247u32, 252u32, 128.0)
                } else {
                    (36u32, 40u32, 52u32, 126.0)
                };
                let rim = if d > -1.3 { 1.0 } else { 0.0 };
                let rr = (r as f64 + rim * 45.0).min(255.0) as u32;
                let gg = (g as f64 + rim * 45.0).min(255.0) as u32;
                let bb = (b as f64 + rim * 50.0).min(255.0) as u32;
                let a = (base_a * cov) as u32;
                px[idx] = blend_px(px[idx], (a << 24) | (rr << 16) | (gg << 8) | bb);
                continue;
            }

            // Main Liquid Glass bezel material
            let sheen = ((1.0 - (u * 0.55 + v * 0.45)).clamp(0.0, 1.0)).powf(1.6);
            let (mut r, mut g, mut b, mut a) = if light {
                (
                    244.0 + 11.0 * sheen,
                    247.0 + 8.0 * sheen,
                    253.0 + 2.0 * sheen,
                    214.0 + 20.0 * hover_t,
                )
            } else {
                (
                    30.0 + 30.0 * sheen,
                    34.0 + 32.0 * sheen,
                    44.0 + 36.0 * sheen,
                    218.0 + 18.0 * hover_t,
                )
            };

            // Inner live window preview viewport
            let di = sd_rounded_box(
                lx - half_w,
                ly - half_h_base,
                inner_hw,
                inner_hh,
                inner_r,
            );
            if di < 0.7 {
                let icov = (0.7 - di).clamp(0.0, 1.0);
                let iu = ((lx - inner_pad) / inner_w).clamp(0.0, 1.0);
                let iv = ((ly - inner_pad) / inner_h).clamp(0.0, 1.0);

                let (pr, pg, pb, pa) = if let Some(tf) = thumb {
                    let (tr, tg, tb) = sample_thumb_bilinear(tf, iu, iv);
                    // Subtle glass reflection diagonal gloss over live thumbnail
                    let gloss = ((1.0 - (iu * 0.7 + iv * 0.9)).clamp(0.0, 1.0)).powi(3) * (18.0 + 10.0 * hover_t);
                    (
                        (tr as f64 + gloss).min(255.0),
                        (tg as f64 + gloss).min(255.0),
                        (tb as f64 + gloss).min(255.0),
                        242.0,
                    )
                } else {
                    // Elegant Apple frosted glass placeholder with soft app-accent ambient glow
                    let glow = (1.0 - ((iu - 0.5).hypot(iv - 0.45) * 1.4).clamp(0.0, 1.0)).powi(2);
                    if light {
                        (
                            (236.0 * (1.0 - glow * 0.25) + ar * glow * 0.25).min(255.0),
                            (240.0 * (1.0 - glow * 0.25) + ag * glow * 0.25).min(255.0),
                            (248.0 * (1.0 - glow * 0.25) + ab * glow * 0.25).min(255.0),
                            220.0,
                        )
                    } else {
                        (
                            (26.0 * (1.0 - glow * 0.35) + ar * glow * 0.35).min(255.0),
                            (30.0 * (1.0 - glow * 0.35) + ag * glow * 0.35).min(255.0),
                            (40.0 * (1.0 - glow * 0.35) + ab * glow * 0.35).min(255.0),
                            226.0,
                        )
                    }
                };

                // Soft bottom scrim inside thumbnail so floating app title stays 100% legible
                let scrim = ((iv - 0.68) / 0.32).clamp(0.0, 1.0).powf(1.4);
                let (sr, sg, sb) = if light {
                    (
                        pr * (1.0 - scrim * 0.48) + 248.0 * (scrim * 0.48),
                        pg * (1.0 - scrim * 0.48) + 250.0 * (scrim * 0.48),
                        pb * (1.0 - scrim * 0.48) + 255.0 * (scrim * 0.48),
                    )
                } else {
                    (
                        pr * (1.0 - scrim * 0.62) + 12.0 * (scrim * 0.62),
                        pg * (1.0 - scrim * 0.62) + 14.0 * (scrim * 0.62),
                        pb * (1.0 - scrim * 0.62) + 20.0 * (scrim * 0.62),
                    )
                };

                r = r * (1.0 - icov) + sr * icov;
                g = g * (1.0 - icov) + sg * icov;
                b = b * (1.0 - icov) + sb * icov;
                a = a * (1.0 - icov) + pa * icov;
            }

            // Crisp Liquid Glass specular border rim (top-left bright, active window blue accent glow)
            if d > -2.0 {
                let rim_w = ((d + 2.0) / 2.0).clamp(0.0, 1.0);
                if is_fg {
                    // Luminous Apple Blue active indicator border
                    let mix = rim_w * (0.78 + 0.16 * hover_t);
                    r = r * (1.0 - mix) + 64.0 * mix;
                    g = g * (1.0 - mix) + 166.0 * mix;
                    b = b * (1.0 - mix) + 255.0 * mix;
                    a = a.max(235.0);
                } else {
                    let spec = (0.30 + 0.58 * sheen + 0.18 * hover_t).min(0.95) * rim_w;
                    r = r * (1.0 - spec) + 255.0 * spec;
                    g = g * (1.0 - spec) + 255.0 * spec;
                    b = b * (1.0 - spec) + 255.0 * spec;
                    a = a.max(220.0);
                }
            }

            let out_a = (a * cov).clamp(0.0, 255.0) as u32;
            let out_r = r.clamp(0.0, 255.0) as u32;
            let out_g = g.clamp(0.0, 255.0) as u32;
            let out_b = b.clamp(0.0, 255.0) as u32;
            px[idx] = blend_px(px[idx], (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b);
        }
    }
}

fn draw_stage_card_overlays(
    px: &mut [u32],
    mem_dc: HDC,
    buf_w: i32,
    buf_h: i32,
    slot: &CardSlot,
    has_thumb: bool,
    light: bool,
) {
    // 0. If no live thumbnail yet (e.g. minimized window), draw a centered crisp app icon inside card
    if !has_thumb {
        let big_sz = 44;
        let cx = (slot.x + slot.w * 0.5).round() as i32 - big_sz / 2;
        let cy = (slot.y + slot.h * 0.44).round() as i32 - big_sz / 2;
        if let Some(ref src_256) = slot.app.pixels_256 {
            blit_supersampled_256(px, buf_w, buf_h, src_256, cx, cy, big_sz);
        } else if !slot.app.icon.is_invalid() {
            unsafe {
                let _ = DrawIconEx(
                    mem_dc,
                    cx,
                    cy,
                    slot.app.icon,
                    big_sz,
                    big_sz,
                    0,
                    None,
                    DI_NORMAL,
                );
            }
        }
    }

    // 1. Floating App Icon Medallion anchored at bottom-left corner of card (signature iPadOS look!)
    let badge_sz = 36;
    let bx = (slot.x - 5.0).round() as i32;
    let by = (slot.y + slot.h - (badge_sz as f64) + 5.0).round() as i32;

    // Soft glass medallion backing + white rim
    let med_bg = if light { 0xE8FFFFFF } else { 0xDD282C38 };
    let med_rim = if light { 0x55FFFFFF } else { 0x44FFFFFF };
    fill_rounded_rect(px, buf_w, buf_h, bx - 1, by - 1, badge_sz + 2, badge_sz + 2, 11.0, med_rim);
    fill_rounded_rect(px, buf_w, buf_h, bx, by, badge_sz, badge_sz, 10.0, med_bg);

    let icon_sz = 26;
    let ix = bx + (badge_sz - icon_sz) / 2;
    let iy = by + (badge_sz - icon_sz) / 2;
    if let Some(ref src_256) = slot.app.pixels_256 {
        blit_supersampled_256(px, buf_w, buf_h, src_256, ix, iy, icon_sz);
    } else if !slot.app.icon.is_invalid() {
        unsafe {
            let _ = DrawIconEx(
                mem_dc,
                ix,
                iy,
                slot.app.icon,
                icon_sz,
                icon_sz,
                0,
                None,
                DI_NORMAL,
            );
        }
    }

    // 2. App Name Text beside the floating icon medallion
    let text_x = bx + badge_sz + 6;
    let text_w = ((slot.x + slot.w - 14.0) as i32 - text_x).max(40);
    let text_y = (slot.y + slot.h - 28.0).round() as i32;
    draw_text_gdi(
        px,
        buf_w,
        buf_h,
        mem_dc,
        &slot.app.app_name,
        text_x,
        text_y,
        text_w,
        22,
        13,
        true,
        light,
        DT_LEFT,
    );

    // 3. Active app tiny blue pill dot if foreground
    if slot.app.is_foreground {
        let dot_x = (slot.x + 12.0).round() as i32;
        let dot_y = (slot.y + 12.0).round() as i32;
        fill_rounded_rect(px, buf_w, buf_h, dot_x, dot_y, 8, 8, 4.0, 0xFF0A84FF);
    }

    // 4. Hover Controls: Apple-style Close (×) & Minimize (−) circular glass buttons
    if slot.hover_t > 0.15 {
        let alpha = ((slot.hover_t.clamp(0.0, 1.0)) * 235.0) as u32;
        let r = 11;
        // Red close pill
        let cx = slot.close_cx.round() as i32;
        let cy = slot.close_cy.round() as i32;
        fill_rounded_rect(
            px,
            buf_w,
            buf_h,
            cx - r,
            cy - r,
            r * 2,
            r * 2,
            r as f64,
            (alpha << 24) | 0x00FF3B30,
        );
        draw_text_gdi(
            px,
            buf_w,
            buf_h,
            mem_dc,
            "×",
            cx - r,
            cy - r - 1,
            r * 2,
            r * 2,
            15,
            true,
            false,
            DT_CENTER,
        );

        // Amber/glass minimize pill
        let mx = slot.min_cx.round() as i32;
        let my = slot.min_cy.round() as i32;
        fill_rounded_rect(
            px,
            buf_w,
            buf_h,
            mx - r,
            my - r,
            r * 2,
            r * 2,
            r as f64,
            (alpha << 24) | 0x00FF9F0A,
        );
        draw_text_gdi(
            px,
            buf_w,
            buf_h,
            mem_dc,
            "−",
            mx - r,
            my - r - 1,
            r * 2,
            r * 2,
            15,
            true,
            false,
            DT_CENTER,
        );
    }
}

fn draw_glass_pill(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    radius: f64,
    light: bool,
    accent_rim: bool,
) {
    let bg = if light { 0xD8F5F7FC } else { 0xDA1E212B };
    let rim = if accent_rim {
        0xAA3B9EFF
    } else if light {
        0xAAFFFFFF
    } else {
        0x48FFFFFF
    };
    // Soft shadow
    fill_rounded_rect(px, buf_w, buf_h, rx + 2, ry + 5, rw, rh, radius, 0x3A000000);
    // Specular rim
    fill_rounded_rect(px, buf_w, buf_h, rx - 1, ry - 1, rw + 2, rh + 2, radius + 1.0, rim);
    // Frosted glass core
    fill_rounded_rect(px, buf_w, buf_h, rx, ry, rw, rh, radius, bg);
}

#[inline]
fn sd_rounded_box(px: f64, py: f64, bx: f64, by: f64, r: f64) -> f64 {
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sample_thumb_bilinear(tf: &ThumbFrame, u: f64, v: f64) -> (u32, u32, u32) {
    let fx = (u * (tf.width - 1) as f64).clamp(0.0, (tf.width - 1) as f64);
    let fy = (v * (tf.height - 1) as f64).clamp(0.0, (tf.height - 1) as f64);
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let x1 = (x0 + 1).min(tf.width - 1);
    let y1 = (y0 + 1).min(tf.height - 1);
    let tx = fx - x0 as f64;
    let ty = fy - y0 as f64;

    let p00 = tf.pixels[(y0 * tf.width + x0) as usize];
    let p10 = tf.pixels[(y0 * tf.width + x1) as usize];
    let p01 = tf.pixels[(y1 * tf.width + x0) as usize];
    let p11 = tf.pixels[(y1 * tf.width + x1) as usize];

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let r = (((p00 >> 16) & 0xFF) as f64 * w00
        + ((p10 >> 16) & 0xFF) as f64 * w10
        + ((p01 >> 16) & 0xFF) as f64 * w01
        + ((p11 >> 16) & 0xFF) as f64 * w11) as u32;
    let g = (((p00 >> 8) & 0xFF) as f64 * w00
        + ((p10 >> 8) & 0xFF) as f64 * w10
        + ((p01 >> 8) & 0xFF) as f64 * w01
        + ((p11 >> 8) & 0xFF) as f64 * w11) as u32;
    let b = ((p00 & 0xFF) as f64 * w00
        + (p10 & 0xFF) as f64 * w10
        + (p01 & 0xFF) as f64 * w01
        + (p11 & 0xFF) as f64 * w11) as u32;
    (r.min(255), g.min(255), b.min(255))
}

#[inline]
fn blend_px(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;

    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let inv = 255 - sa;
    let out_a = (sa + (da * inv) / 255).min(255);
    let out_r = ((sr * sa) / 255 + (dr * inv) / 255).min(255);
    let out_g = ((sg * sa) / 255 + (dg * inv) / 255).min(255);
    let out_b = ((sb * sa) / 255 + (db * inv) / 255).min(255);
    (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b
}

fn fill_rounded_rect(
    px: &mut [u32],
    w: i32,
    h: i32,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    radius: f64,
    argb: u32,
) {
    let x0 = rx.max(0);
    let y0 = ry.max(0);
    let x1 = (rx + rw).min(w);
    let y1 = (ry + rh).min(h);
    let base_a = ((argb >> 24) & 0xFF) as f64;
    let rgb = argb & 0x00FFFFFF;

    for y in y0..y1 {
        let row = (y * w) as usize;
        for x in x0..x1 {
            let cx = ((x - rx) as f64 - rw as f64 / 2.0).abs() - (rw as f64 / 2.0 - radius);
            let cy = ((y - ry) as f64 - rh as f64 / 2.0).abs() - (rh as f64 / 2.0 - radius);
            let d = cx.max(0.0).hypot(cy.max(0.0)) + cx.max(cy).min(0.0) - radius;
            if d <= 0.5 {
                let cov = (0.5 - d).clamp(0.0, 1.0);
                let a = (base_a * cov) as u32;
                let idx = row + x as usize;
                px[idx] = blend_px(px[idx], (a << 24) | rgb);
            }
        }
    }
}

fn blit_supersampled_256(
    dst: &mut [u32],
    dst_w: i32,
    dst_h: i32,
    src_256: &[u32],
    dx: i32,
    dy: i32,
    size: i32,
) {
    let scale = 256.0 / (size as f64);
    for oy in 0..size {
        let py = dy + oy;
        if py < 0 || py >= dst_h {
            continue;
        }
        let sy0 = ((oy as f64) * scale).floor() as usize;
        let sy1 = (((oy + 1) as f64) * scale).ceil().min(256.0) as usize;
        for ox in 0..size {
            let px_x = dx + ox;
            if px_x < 0 || px_x >= dst_w {
                continue;
            }
            let sx0 = ((ox as f64) * scale).floor() as usize;
            let sx1 = (((ox + 1) as f64) * scale).ceil().min(256.0) as usize;

            let mut sum_a = 0u32;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;
            let mut count = 0u32;

            for sy in sy0..sy1 {
                let row = sy * 256;
                for sx in sx0..sx1 {
                    let p = src_256[row + sx];
                    let a = (p >> 24) & 0xFF;
                    let r = (p >> 16) & 0xFF;
                    let g = (p >> 8) & 0xFF;
                    let b = p & 0xFF;
                    sum_a += a;
                    sum_r += (r * a) / 255;
                    sum_g += (g * a) / 255;
                    sum_b += (b * a) / 255;
                    count += 1;
                }
            }
            if count == 0 || sum_a == 0 {
                continue;
            }
            let sa = (sum_a / count).min(255);
            let sr = (sum_r / count).min(255);
            let sg = (sum_g / count).min(255);
            let sb = (sum_b / count).min(255);

            let idx = (py * dst_w + px_x) as usize;
            let d = dst[idx];
            let da = (d >> 24) & 0xFF;
            let dr = (d >> 16) & 0xFF;
            let dg = (d >> 8) & 0xFF;
            let db = d & 0xFF;

            let inv = 255 - sa;
            let oa = (sa + (da * inv) / 255).min(255);
            let or = (sr + (dr * inv) / 255).min(255);
            let og = (sg + (dg * inv) / 255).min(255);
            let ob = (sb + (db * inv) / 255).min(255);
            dst[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_gdi(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    hdc: HDC,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    size: i32,
    bold: bool,
    light: bool,
    align: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let rx0 = x.max(0);
    let ry0 = y.max(0);
    let rx1 = (x + w).min(buf_w);
    let ry1 = (y + h).min(buf_h);
    if rx1 <= rx0 || ry1 <= ry0 {
        return;
    }

    // Snapshot original alpha in the text bounding rect (GDI DrawTextW zeroes alpha on painted pixels!)
    let rw = (rx1 - rx0) as usize;
    let rh = (ry1 - ry0) as usize;
    let mut orig_alpha = vec![0u8; rw * rh];
    for yy in 0..rh {
        let row = ((ry0 + yy as i32) * buf_w) as usize;
        for xx in 0..rw {
            orig_alpha[yy * rw + xx] = ((px[row + (rx0 + xx as i32) as usize] >> 24) & 0xFF) as u8;
        }
    }

    unsafe {
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            if bold { 600 } else { 400 },
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            w!("Microsoft YaHei UI"),
        );
        let old_f = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(
            hdc,
            COLORREF(if light { 0x0018181B } else { 0x00F6F7FB }),
        );
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        SelectObject(hdc, old_f);
        let _ = DeleteObject(font);
        let _ = GdiFlush();
    }

    // Restore crisp premultiplied alpha wherever GDI drew text pixels
    for yy in 0..rh {
        let row = ((ry0 + yy as i32) * buf_w) as usize;
        for xx in 0..rw {
            let idx = row + (rx0 + xx as i32) as usize;
            let cur = px[idx];
            let a = (cur >> 24) & 0xFF;
            if a == 0 {
                let oa = orig_alpha[yy * rw + xx] as u32;
                let rgb = cur & 0x00FFFFFF;
                if oa > 0 || rgb != 0 {
                    let new_a = oa.max(242);
                    let r = ((cur >> 16) & 0xFF).min(new_a);
                    let g = ((cur >> 8) & 0xFF).min(new_a);
                    let b = (cur & 0xFF).min(new_a);
                    px[idx] = (new_a << 24) | (r << 16) | (g << 8) | b;
                }
            }
        }
    }
}

impl Drop for StageManager {
    fn drop(&mut self) {
        self.finish_zoom_immediately();
    }
}

unsafe extern "system" fn rail_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK {
        push_stage_click(hwnd, lparam, false);
        return LRESULT(0);
    }
    if msg == WM_RBUTTONDOWN || msg == WM_RBUTTONDBLCLK {
        push_stage_click(hwnd, lparam, true);
        return LRESULT(0);
    }
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam.0 >> 16) as u16) as i16 as i32;
        WHEEL_DELTA_ACCUM.fetch_add(delta, Ordering::SeqCst);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn backdrop_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK {
        push_stage_click(hwnd, lparam, false);
        return LRESULT(0);
    }
    if msg == WM_RBUTTONDOWN || msg == WM_RBUTTONDBLCLK {
        push_stage_click(hwnd, lparam, true);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn zoom_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

static DESKTOP_CORNER_CLICKED: AtomicBool = AtomicBool::new(false);

/// Bottom-right native-style "Show Desktop" edge hotspot (`12x40`), invisible at rest
/// (`alpha = 1` clickable) and subtly illuminated on hover with a sleek glass edge bar.
pub struct DesktopCorner {
    pub hwnd: HWND,
    surf: DibSurface,
    hovered: bool,
    light_theme: bool,
    visible: bool,
    screen_w: i32,
    screen_h: i32,
}

impl DesktopCorner {
    pub fn create() -> Self {
        unsafe {
            let cls = w!("WinNativeShell_DesktopCorner");
            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(corner_wnd_proc),
                lpszClassName: cls,
                ..Default::default()
            });
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls,
                w!("ShowDesktopCorner"),
                WS_POPUP,
                (sw - 12).max(0),
                (sh - 40).max(0),
                12,
                40,
                None,
                None,
                None,
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            let mut corner = Self {
                hwnd,
                surf: DibSurface::empty(),
                hovered: false,
                light_theme: false,
                visible: false,
                screen_w: sw,
                screen_h: sh,
            };
            corner.render(false, false);
            corner
        }
    }

    pub fn take_click(&self) -> bool {
        DESKTOP_CORNER_CLICKED.swap(false, Ordering::SeqCst)
    }

    pub fn tick(&mut self, fullscreen: bool, light_theme: bool) {
        if self.hwnd.is_invalid() {
            return;
        }
        if fullscreen {
            if self.visible {
                self.visible = false;
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            return;
        }

        let (sw, sh, pt) = unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN), p)
        };
        let hovered = pt.x >= sw - 14 && pt.y >= sh - 44 && pt.x <= sw && pt.y <= sh;
        let dirty = !self.visible
            || hovered != self.hovered
            || light_theme != self.light_theme
            || sw != self.screen_w
            || sh != self.screen_h;
        if dirty {
            self.hovered = hovered;
            self.light_theme = light_theme;
            self.screen_w = sw;
            self.screen_h = sh;
            self.visible = true;
            self.render(hovered, light_theme);
        }
    }

    fn render(&mut self, hovered: bool, light_theme: bool) {
        const W: i32 = 12;
        const H: i32 = 40;
        self.surf.ensure(W, H);
        if self.surf.bits.is_null() {
            return;
        }
        unsafe {
            let px = self.surf.pixels_mut();
            // Alpha = 1 across the hit area keeps Win32 mouse hit-testing 100% active while invisible
            px.fill(0x0100_0000);
            let bar_col = if hovered {
                if light_theme {
                    0xCC1E1E24
                } else {
                    0xD8FFFFFF
                }
            } else if light_theme {
                0x281E1E24
            } else {
                0x2AFFFFFF
            };
            fill_rounded_rect(px, W, H, 6, 6, 4, 28, 2.0, bar_col);

            let screen_dc = GetDC(None);
            let pt_dst = POINT {
                x: (self.screen_w - W).max(0),
                y: (self.screen_h - H).max(0),
            };
            let sz = SIZE { cx: W, cy: H };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                screen_dc,
                Some(&pt_dst),
                Some(&sz),
                self.surf.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, screen_dc);
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                pt_dst.x,
                pt_dst.y,
                W,
                H,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNA);
        }
    }
}

unsafe extern "system" fn corner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK {
        DESKTOP_CORNER_CLICKED.store(true, Ordering::SeqCst);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
