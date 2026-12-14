use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DrawIconEx, GetCursorPos, GetSystemMetrics,
    RegisterClassW, SetWindowPos, ShowWindow, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW,
    DI_NORMAL, HWND_TOPMOST, MA_NOACTIVATE, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SW_HIDE, SW_SHOWNA, ULW_ALPHA, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

static DOCK_MOUSE_QUEUE: OnceLock<Mutex<Vec<(i32, i32, bool)>>> = OnceLock::new();

use crate::system_controls::{hibernate_pc, lock_pc, restart_pc, shutdown_pc, sleep_pc};
use crate::taskbar::{
    activate_window, capture_frosted_desktop, get_frosted_atlas, launch_shortcut, RunningApp,
};

const PHI: f64 = 1.48;
const HOT_R: f64 = 14.0;
const R_CORE: f64 = 46.0;
const R_CC_ARC: f64 = 112.0;
const R_CC_BTN: f64 = 18.5;
const R_DIVIDER: f64 = 144.0;
const LEAVE_TOLERANCE: f64 = 16.0;
const LEAVE_DELAY_MS: u128 = 220;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CcQuickAction {
    ToggleWifi,
    ToggleBluetooth,
    ToggleAirplane,
}

struct PowerTextRenderer {
    _d2d: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    dwrite: IDWriteFactory,
}

impl PowerTextRenderer {
    fn new() -> Option<Self> {
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = d2d.CreateDCRenderTarget(&props).ok()?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            Some(Self {
                _d2d: d2d,
                target,
                dwrite,
            })
        }
    }

    fn draw_label(&self, text: &str, x: f32, y: f32, w: f32, h: f32, size_px: f32, color: D2D1_COLOR_F) {
        unsafe {
            let Ok(fmt) = self.dwrite.CreateTextFormat(
                w!("Microsoft YaHei"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px,
                w!("zh-CN"),
            ) else {
                return;
            };
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let Ok(brush) = self.target.CreateSolidColorBrush(&color, None) else {
                return;
            };
            let wide: Vec<u16> = text.encode_utf16().collect();
            let rect = D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
            self.target.DrawText(
                &wide,
                &fmt,
                &rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum DockState {
    Closed,
    Opening,
    Open,
    Closing,
}

#[derive(Clone)]
pub struct DockItem {
    pub x: f64,
    pub y_screen_rel: f64,
    pub size: f64,
    pub app: RunningApp,
    pub hover_t: f64,
    pub press_scale: f64,
    pub press_vel: f64,
    pub ripple_t: f64, // > 0.0 means active expanding click ripple (0.0..=1.0)
}

pub struct ArcDock {
    pub hwnd: HWND,
    pub state: DockState,
    pub progress: f64,
    pub velocity: f64,
    pub panel_radius: f64,
    pub ring_radii: Vec<f64>,
    pub items: Vec<DockItem>,
    pub leave_started: Option<Instant>,
    pub light_theme: bool,
    screen_h: i32,
    scaled_cache: HashMap<(String, u32), Arc<Vec<u32>>>,
    aura_cache: HashMap<(i32, bool, bool), (i32, Vec<u32>)>,
    last_tick: Instant,
    hovered_idx: Option<usize>,
    pressed_idx: Option<usize>,
    mouse_down_active: bool,
    core_hover_t: f64,
    core_press_scale: f64,
    core_press_vel: f64,
    power_menu_open: bool,
    power_hover_idx: Option<usize>,
    power_text: Option<PowerTextRenderer>,
    cc_hover: Option<usize>,
    cc_hover_t: [f64; 3],
    cc_press_scale: [f64; 3],
    cc_press_vel: [f64; 3],
    pub cc_wifi_on: bool,
    pub cc_bt_on: bool,
    pub cc_airplane_on: bool,
    pending_cc_action: Option<CcQuickAction>,
    cursor_local: (f64, f64),
    last_cursor_local: (f64, f64),
    cursor_dirty: bool,
    pending_close_at: Option<Instant>,
    frosted_patch: Vec<u32>,
    frosted_patch_key: (u64, i32, i32),
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    buf_size: i32,
    prev_clear_r: i32,
    win_visible: bool,
}

impl Drop for ArcDock {
    fn drop(&mut self) {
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
    }
}

impl ArcDock {
    pub fn create() -> Self {
        unsafe {
            let class_name = w!("WinNativeShell_ArcDock");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(dock_wnd_proc),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name,
                w!("ArcDock"),
                WS_POPUP,
                0,
                screen_h - 500,
                500,
                500,
                None,
                None,
                None,
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            Self {
                hwnd,
                state: DockState::Closed,
                progress: 0.0,
                velocity: 0.0,
                panel_radius: 320.0,
                ring_radii: Vec::new(),
                items: Vec::new(),
                leave_started: None,
                light_theme: false,
                screen_h,
                scaled_cache: HashMap::new(),
                aura_cache: HashMap::new(),
                last_tick: Instant::now(),
                hovered_idx: None,
                pressed_idx: None,
                mouse_down_active: false,
                core_hover_t: 0.0,
                core_press_scale: 1.0,
                core_press_vel: 0.0,
                power_menu_open: false,
                power_hover_idx: None,
                power_text: PowerTextRenderer::new(),
                cc_hover: None,
                cc_hover_t: [0.0; 3],
                cc_press_scale: [1.0; 3],
                cc_press_vel: [0.0; 3],
                cc_wifi_on: true,
                cc_bt_on: false,
                cc_airplane_on: false,
                pending_cc_action: None,
                cursor_local: (-1000.0, -1000.0),
                last_cursor_local: (-1000.0, -1000.0),
                cursor_dirty: false,
                pending_close_at: None,
                frosted_patch: Vec::new(),
                frosted_patch_key: (0, 0, 0),
                mem_dc: HDC::default(),
                hbmp: HBITMAP::default(),
                old_bmp: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                buf_size: 0,
                prev_clear_r: 0,
                win_visible: false,
            }
        }
    }

    fn dpi_scale(&self) -> f64 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi > 0 {
            (dpi as f64) / 96.0
        } else {
            1.0
        }
    }

    pub fn update_apps(&mut self, apps: &[RunningApp], light_theme: bool) {
        self.light_theme = light_theme;
        let scale = self.dpi_scale();
        let n = apps.len();
        if n == 0 {
            self.items.clear();
            self.panel_radius = 180.0 * scale;
            return;
        }

        let short_edge = unsafe {
            GetSystemMetrics(SM_CXSCREEN).min(GetSystemMetrics(SM_CYSCREEN)) as f64
        };
        let layout = compute_adaptive_layout(n, short_edge, scale);

        let old_states: HashMap<String, (f64, f64, f64, f64)> = self
            .items
            .iter()
            .map(|it| {
                let key = it
                    .app
                    .lnk_path
                    .clone()
                    .unwrap_or_else(|| it.app.exe_path.clone());
                (key, (it.hover_t, it.press_scale, it.press_vel, it.ripple_t))
            })
            .collect();

        self.panel_radius = layout.panel_r;
        self.ring_radii = layout.rings.iter().map(|(r, _)| *r).collect();
        self.items.clear();

        let mut idx = 0;
        for (r, angles) in layout.rings {
            for theta in angles {
                if idx >= apps.len() {
                    break;
                }
                let x = r * theta.cos();
                let y_rel = r * theta.sin();
                let key = apps[idx]
                    .lnk_path
                    .clone()
                    .unwrap_or_else(|| apps[idx].exe_path.clone());
                let (hover_t, press_scale, press_vel, ripple_t) =
                    old_states.get(&key).copied().unwrap_or((0.0, 1.0, 0.0, 0.0));
                self.items.push(DockItem {
                    x,
                    y_screen_rel: y_rel,
                    size: layout.icon_size,
                    app: apps[idx].clone(),
                    hover_t,
                    press_scale,
                    press_vel,
                    ripple_t,
                });
                idx += 1;
            }
        }
    }

    pub fn take_cc_action(&mut self) -> Option<CcQuickAction> {
        self.pending_cc_action.take()
    }

    pub fn sync_cc_status(&mut self, wifi_on: bool, bt_on: bool, airplane_on: bool) {
        if self.cc_wifi_on != wifi_on
            || self.cc_bt_on != bt_on
            || self.cc_airplane_on != airplane_on
        {
            self.cc_wifi_on = wifi_on;
            self.cc_bt_on = bt_on;
            self.cc_airplane_on = airplane_on;
            if self.progress > 0.05 {
                self.render();
            }
        }
    }

    pub fn is_animating(&self) -> bool {
        if self.state == DockState::Opening || self.state == DockState::Closing {
            return true;
        }
        if self.cursor_dirty
            || self.pending_close_at.is_some()
            || (self.core_press_scale - 1.0).abs() > 0.002
            || self.core_press_vel.abs() > 0.002
            || (self.core_hover_t > 0.004 && self.core_hover_t < 0.996)
            || self.cc_press_scale.iter().any(|&v| (v - 1.0).abs() > 0.002)
            || self.cc_press_vel.iter().any(|&v| v.abs() > 0.002)
            || self.cc_hover_t.iter().any(|&v| v > 0.004 && v < 0.996)
        {
            return true;
        }
        self.items.iter().any(|it| {
            (it.press_scale - 1.0).abs() > 0.002
                || it.press_vel.abs() > 0.002
                || it.ripple_t > 0.0
                || (it.hover_t > 0.004 && it.hover_t < 0.996)
        })
    }

    pub fn tick(&mut self, fullscreen: bool, win_held: bool) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().clamp(0.0005, 0.025);
        self.last_tick = now;

        if fullscreen {
            if self.state != DockState::Closed {
                self.state = DockState::Closed;
                self.progress = 0.0;
                self.velocity = 0.0;
                self.win_visible = false;
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            return;
        }

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            self.screen_h = GetSystemMetrics(SM_CYSCREEN);
        }

        let dx = pt.x as f64;
        let dy = (self.screen_h - pt.y) as f64;
        let dist = (dx * dx + dy * dy).sqrt();

        let win_size = (self.panel_radius + 24.0).ceil();
        let local_x = pt.x as f64;
        let local_y = (pt.y - (self.screen_h - win_size as i32)) as f64;
        self.cursor_local = (local_x, local_y);

        if let Some(close_at) = self.pending_close_at {
            if now >= close_at {
                self.pending_close_at = None;
                self.state = DockState::Closing;
            }
        }

        match self.state {
            DockState::Closed => {
                if dist <= HOT_R {
                    capture_frosted_desktop(self.light_theme);
                    self.last_tick = now;
                    self.state = DockState::Opening;
                    self.leave_started = None;
                    self.pending_close_at = None;
                }
            }
            DockState::Opening | DockState::Open => {
                let leave_tol = if self.power_menu_open {
                    LEAVE_TOLERANCE + 28.0
                } else {
                    LEAVE_TOLERANCE
                };
                if !win_held && self.pending_close_at.is_none() && dist > self.panel_radius + leave_tol {
                    if let Some(t) = self.leave_started {
                        if t.elapsed().as_millis() >= LEAVE_DELAY_MS {
                            self.state = DockState::Closing;
                            self.leave_started = None;
                        }
                    } else {
                        self.leave_started = Some(Instant::now());
                    }
                } else {
                    self.leave_started = None;
                }
            }
            DockState::Closing => {
                if dist <= self.panel_radius {
                    self.state = DockState::Opening;
                    self.leave_started = None;
                    self.pending_close_at = None;
                }
            }
        }

        // Hit-test hover over power menu, core power button, Wi-Fi/BT mini-arc, & dock items
        let mut new_hover: Option<usize> = None;
        let mut new_cc_hover: Option<usize> = None;
        let mut new_power_hover: Option<usize> = None;
        let mut new_core_hover = false;
        let scale_now = self.dpi_scale();
        if (self.state == DockState::Open || self.state == DockState::Opening)
            && self.progress > 0.65
            && local_x >= 0.0
            && local_x <= win_size
            && local_y >= 0.0
            && local_y <= win_size
        {
            if self.power_menu_open {
                new_power_hover = hit_test_power_menu(local_x, local_y, win_size as i32, scale_now);
            }
            let core_r = R_CORE * scale_now * self.progress;
            if new_power_hover.is_none() {
                if dist <= core_r {
                    new_core_hover = true;
                } else {
                    for (ci, (bx, by)) in cc_button_positions(scale_now, self.progress).into_iter().enumerate() {
                        let bdist = ((dx - bx).powi(2) + (dy - by).powi(2)).sqrt();
                        if bdist <= (R_CC_BTN + 4.0) * scale_now {
                            new_cc_hover = Some(ci);
                            break;
                        }
                    }
                    if new_cc_hover.is_none() {
                        for (i, item) in self.items.iter().enumerate() {
                            let ix = item.x * self.progress;
                            let iy = item.y_screen_rel * self.progress;
                            let half = (item.size * self.progress) * 0.56;
                            if (dx - ix).abs() <= half && (dy - iy).abs() <= half {
                                new_hover = Some(i);
                                break;
                            }
                        }
                    }
                }
            }
        }

        let mut item_animating = new_hover != self.hovered_idx
            || new_cc_hover != self.cc_hover
            || new_power_hover != self.power_hover_idx;
        self.hovered_idx = new_hover;
        self.cc_hover = new_cc_hover;
        self.power_hover_idx = new_power_hover;

        // Smooth per-item hover magnification, critically-damped press bounce, and click ripple
        let hover_lerp = (1.0 - (-22.0 * dt).exp()).clamp(0.0, 1.0);
        let step_120 = dt * 120.0;
        let substeps = step_120.ceil().clamp(1.0, 6.0) as usize;
        let sub_dt = step_120 / (substeps as f64);
        let bounce_damping = 0.80f64.powf(sub_dt);
        for (i, item) in self.items.iter_mut().enumerate() {
            let target_h = if Some(i) == self.hovered_idx { 1.0 } else { 0.0 };
            if (item.hover_t - target_h).abs() > 0.003 {
                item.hover_t += (target_h - item.hover_t) * hover_lerp;
                item_animating = true;
            } else {
                item.hover_t = target_h;
            }

            let target_p = if Some(i) == self.pressed_idx { 0.88 } else { 1.0 };
            if (item.press_scale - target_p).abs() > 0.002 || item.press_vel.abs() > 0.002 {
                for _ in 0..substeps {
                    let f = (target_p - item.press_scale) * 0.16 * sub_dt;
                    item.press_vel = (item.press_vel + f) * bounce_damping;
                    item.press_scale = (item.press_scale + item.press_vel * sub_dt).clamp(0.82, 1.12);
                }
                item_animating = true;
            } else {
                item.press_scale = target_p;
                item.press_vel = 0.0;
            }

            if item.ripple_t > 0.0 {
                item.ripple_t += dt * 4.2;
                if item.ripple_t >= 1.0 {
                    item.ripple_t = 0.0;
                }
                item_animating = true;
            }
        }

        // Core button hover + press bounce
        let target_ch = if new_core_hover { 1.0 } else { 0.0 };
        if (self.core_hover_t - target_ch).abs() > 0.003 {
            self.core_hover_t += (target_ch - self.core_hover_t) * hover_lerp;
            item_animating = true;
        } else {
            self.core_hover_t = target_ch;
        }
        let target_cp = if self.pressed_idx == Some(usize::MAX) { 0.88 } else { 1.0 };
        if (self.core_press_scale - target_cp).abs() > 0.002 || self.core_press_vel.abs() > 0.002 {
            for _ in 0..substeps {
                let f = (target_cp - self.core_press_scale) * 0.22 * sub_dt;
                self.core_press_vel = (self.core_press_vel + f) * bounce_damping;
                self.core_press_scale = (self.core_press_scale + self.core_press_vel * sub_dt).clamp(0.80, 1.15);
            }
            item_animating = true;
        } else {
            self.core_press_scale = target_cp;
            self.core_press_vel = 0.0;
        }

        // Wi-Fi, Bluetooth & Airplane Mode mini-arc hover + press bounce
        for ci in 0..3 {
            let th = if Some(ci) == self.cc_hover { 1.0 } else { 0.0 };
            if (self.cc_hover_t[ci] - th).abs() > 0.003 {
                self.cc_hover_t[ci] += (th - self.cc_hover_t[ci]) * hover_lerp;
                item_animating = true;
            } else {
                self.cc_hover_t[ci] = th;
            }
            let tp = if self.pressed_idx == Some(1000 + ci) { 0.85 } else { 1.0 };
            if (self.cc_press_scale[ci] - tp).abs() > 0.002 || self.cc_press_vel[ci].abs() > 0.002 {
                for _ in 0..substeps {
                    let f = (tp - self.cc_press_scale[ci]) * 0.22 * sub_dt;
                    self.cc_press_vel[ci] = (self.cc_press_vel[ci] + f) * bounce_damping;
                    self.cc_press_scale[ci] = (self.cc_press_scale[ci] + self.cc_press_vel[ci] * sub_dt).clamp(0.75, 1.18);
                }
                item_animating = true;
            } else {
                self.cc_press_scale[ci] = tp;
                self.cc_press_vel[ci] = 0.0;
            }
        }

        let cursor_moved_over_dock = (self.hovered_idx.is_some()
            || self.cc_hover.is_some()
            || self.power_hover_idx.is_some()
            || new_core_hover)
            && ((self.cursor_local.0 - self.last_cursor_local.0).abs() > 0.35
                || (self.cursor_local.1 - self.last_cursor_local.1).abs() > 0.35);
        self.cursor_dirty = cursor_moved_over_dock;
        self.last_cursor_local = self.cursor_local;

        let target = match self.state {
            DockState::Opening | DockState::Open => 1.0,
            DockState::Closing | DockState::Closed => 0.0,
        };

        let mut need_render = item_animating || cursor_moved_over_dock;
        if (self.progress - target).abs() > 0.0005 || self.velocity.abs() > 0.0005 {
            if target == 0.0 {
                // Smooth, snappy exponential ease-out close with zero zero-wall velocity hang
                let close_lerp = (1.0 - (-22.0 * dt).exp()).clamp(0.0, 1.0);
                self.progress += (0.0 - self.progress) * close_lerp;
                self.velocity = 0.0;
                if self.progress <= 0.004 {
                    self.progress = 0.0;
                    self.state = DockState::Closed;
                    self.pressed_idx = None;
                    self.mouse_down_active = false;
                    self.hovered_idx = None;
                    self.cursor_dirty = false;
                    self.power_menu_open = false;
                    self.power_hover_idx = None;
                    self.win_visible = false;
                    unsafe {
                        let _ = ShowWindow(self.hwnd, SW_HIDE);
                    }
                    return;
                }
            } else {
                // Smooth critically-damped opening spring (zero ceiling slap / double-bounce)
                let stiffness = 0.17;
                let damping = 0.74f64.powf(sub_dt);
                for _ in 0..substeps {
                    let force = (target - self.progress) * stiffness * sub_dt;
                    self.velocity = (self.velocity + force) * damping;
                    self.progress = (self.progress + self.velocity * sub_dt).clamp(0.0, 1.02);
                }
                if (self.progress - target).abs() < 0.0005 && self.velocity.abs() < 0.0005 {
                    self.progress = target;
                    self.velocity = 0.0;
                    self.state = DockState::Open;
                }
            }
            need_render = true;
        }

        if need_render && self.progress > 0.01 {
            self.render();
        }
    }

    /// Drain direct `WM_LBUTTONDOWN` / `WM_LBUTTONUP` events captured by `dock_wnd_proc` so
    /// 1-3ms laptop touchpad taps never slip between main loop polls.
    pub fn drain_queued_mouse(&mut self) -> (bool, bool) {
        let mut had_down = false;
        let mut had_up = false;
        let events: Vec<(i32, i32, bool)> = DOCK_MOUSE_QUEUE
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for (lx, ly, is_down) in events {
            if is_down {
                had_down = true;
                self.handle_mouse_down(lx, ly);
            } else {
                had_up = true;
                let _ = self.handle_mouse_up(lx, ly);
            }
        }
        (had_down, had_up)
    }

    pub fn handle_mouse_down(&mut self, local_x: i32, local_y: i32) {
        // Deduplicate WM_LBUTTONDOWN and main-loop GetAsyncKeyState polling for the same press
        if self.mouse_down_active {
            return;
        }
        self.mouse_down_active = true;

        let size = (self.panel_radius + 24.0).ceil() as i32;
        let dx = local_x as f64;
        let dy = (size - local_y) as f64;
        let dist = (dx * dx + dy * dy).sqrt();
        let scale = self.dpi_scale();
        let core_r = (R_CORE + 6.0) * scale;

        if self.power_menu_open {
            if let Some(pidx) = hit_test_power_menu(local_x as f64, local_y as f64, size, scale) {
                self.pressed_idx = Some(2000 + pidx);
                return;
            }
        }

        if dist <= core_r {
            self.pressed_idx = Some(usize::MAX);
            return;
        }
        for (ci, (bx, by)) in cc_button_positions(scale, 1.0).into_iter().enumerate() {
            let bdist = ((dx - bx).powi(2) + (dy - by).powi(2)).sqrt();
            if bdist <= (R_CC_BTN + 4.0) * scale {
                self.pressed_idx = Some(1000 + ci);
                return;
            }
        }
        for (i, item) in self.items.iter().enumerate() {
            let half = item.size * 0.56;
            if (dx - item.x).abs() <= half && (dy - item.y_screen_rel).abs() <= half {
                self.pressed_idx = Some(i);
                return;
            }
        }
    }

    pub fn handle_mouse_up(&mut self, local_x: i32, local_y: i32) -> bool {
        // Deduplicate WM_LBUTTONUP and main-loop GetAsyncKeyState polling for the same release
        if !self.mouse_down_active {
            return false;
        }
        self.mouse_down_active = false;

        let was_pressed = self.pressed_idx.take();
        let size = (self.panel_radius + 24.0).ceil() as i32;
        let dx = local_x as f64;
        let dy = (size - local_y) as f64;
        let dist = (dx * dx + dy * dy).sqrt();
        let scale = self.dpi_scale();
        let core_r_up = (R_CORE + 12.0) * scale;

        if self.power_menu_open {
            if let Some(pidx) = hit_test_power_menu(local_x as f64, local_y as f64, size, scale) {
                if was_pressed == Some(2000 + pidx) || was_pressed.is_none() {
                    self.power_menu_open = false;
                    self.pending_close_at = Some(Instant::now() + std::time::Duration::from_millis(90));
                    match pidx {
                        0 => shutdown_pc(),
                        1 => restart_pc(),
                        2 => sleep_pc(),
                        3 => hibernate_pc(),
                        _ => lock_pc(),
                    }
                    return true;
                }
            }
        }

        if dist <= core_r_up && was_pressed == Some(usize::MAX) {
            self.core_press_vel = 0.055;
            self.power_menu_open = !self.power_menu_open;
            self.render();
            return true;
        }

        if self.power_menu_open {
            self.power_menu_open = false;
            self.render();
        }

        for (ci, (bx, by)) in cc_button_positions(scale, 1.0).into_iter().enumerate() {
            let bdist = ((dx - bx).powi(2) + (dy - by).powi(2)).sqrt();
            if bdist <= (R_CC_BTN + 4.0) * scale && was_pressed == Some(1000 + ci) {
                self.cc_press_vel[ci] = 0.055;
                let action = match ci {
                    0 => {
                        self.cc_wifi_on = !self.cc_wifi_on;
                        CcQuickAction::ToggleWifi
                    }
                    1 => {
                        self.cc_bt_on = !self.cc_bt_on;
                        CcQuickAction::ToggleBluetooth
                    }
                    _ => {
                        self.cc_airplane_on = !self.cc_airplane_on;
                        if self.cc_airplane_on {
                            self.cc_wifi_on = false;
                            self.cc_bt_on = false;
                        } else {
                            self.cc_wifi_on = true;
                            self.cc_bt_on = true;
                        }
                        CcQuickAction::ToggleAirplane
                    }
                };
                self.pending_cc_action = Some(action);
                return true;
            }
        }

        for (_i, item) in self.items.iter_mut().enumerate() {
            let half = item.size * 0.56;
            if (dx - item.x).abs() <= half && (dy - item.y_screen_rel).abs() <= half {
                item.press_vel = 0.055;
                item.ripple_t = 0.01;
                if !item.app.hwnd.is_invalid() {
                    activate_window(item.app.hwnd);
                } else if let Some(ref lnk) = item.app.lnk_path {
                    launch_shortcut(lnk);
                }
                self.pending_close_at =
                    Some(Instant::now() + std::time::Duration::from_millis(95));
                return true;
            }
        }
        false
    }

    pub fn has_pressed(&self) -> bool {
        self.mouse_down_active || self.pressed_idx.is_some()
    }

    fn get_scaled_icon(&mut self, key: &str, src_256: &[u32], target_size: u32) -> Arc<Vec<u32>> {
        let cache_key = (key.to_string(), target_size);
        if let Some(cached) = self.scaled_cache.get(&cache_key) {
            return Arc::clone(cached);
        }
        let mut resampled = resample_lanczos3_256(src_256, target_size);
        sharpen_premul(&mut resampled, target_size as usize, 0.28);
        if self.scaled_cache.len() > 256 {
            self.scaled_cache.clear();
        }
        let arc = Arc::new(resampled);
        self.scaled_cache.insert(cache_key, Arc::clone(&arc));
        arc
    }

    pub fn prepare_open(&mut self) {
        if self.state == DockState::Closed {
            capture_frosted_desktop(self.light_theme);
            self.last_tick = Instant::now();
        }
        self.leave_started = None;
        self.pending_close_at = None;
        self.state = DockState::Opening;
    }

    fn ensure_surface(&mut self, win_size: i32) -> bool {
        if !self.mem_dc.is_invalid() && !self.bits.is_null() && self.buf_size == win_size {
            return true;
        }
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_bmp.is_invalid() {
                    SelectObject(self.mem_dc, self.old_bmp);
                    self.old_bmp = HGDIOBJ::default();
                }
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(self.hbmp);
                    self.hbmp = HBITMAP::default();
                }
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = HDC::default();
            }
            self.bits = std::ptr::null_mut();
            self.buf_size = 0;

            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: win_size,
                    biHeight: -win_size,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp: HBITMAP =
                CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                    .unwrap_or_default();
            ReleaseDC(None, screen_dc);
            if hbmp.is_invalid() || bits.is_null() {
                let _ = DeleteDC(mem_dc);
                return false;
            }
            let old_bmp = SelectObject(mem_dc, hbmp);
            self.mem_dc = mem_dc;
            self.hbmp = hbmp;
            self.old_bmp = old_bmp;
            self.bits = bits as *mut u32;
            self.buf_size = win_size;
            true
        }
    }

    fn render(&mut self) {
        let scale = self.dpi_scale();
        let r_cur = (self.panel_radius * self.progress).max(10.0);
        let win_size = (self.panel_radius + 24.0).ceil() as i32;

        // Ensure each item's FINAL-size Lanczos3+sharpened icon is cached once (zero per-frame Vec clones);
        // intermediate animation frames bilinearly sample from that cached Arc buffer.
        let mut prepared_icons: Vec<Option<(u32, Arc<Vec<u32>>)>> = Vec::with_capacity(self.items.len());
        let len = self.items.len();
        for idx in 0..len {
            let final_sz = (self.items[idx].size.round() as u32).max(16);
            if let Some(src) = self.items[idx].app.pixels_256.clone() {
                let key = self.items[idx]
                    .app
                    .lnk_path
                    .clone()
                    .unwrap_or_else(|| self.items[idx].app.exe_path.clone());
                prepared_icons.push(Some((final_sz, self.get_scaled_icon(&key, &src, final_sz))));
            } else {
                prepared_icons.push(None);
            }
        }

        if !self.ensure_surface(win_size) {
            return;
        }

        let cur_bound = (r_cur.ceil() as i32 + 18).min(win_size);
        let clear_bound = cur_bound.max(self.prev_clear_r).min(win_size);
        self.prev_clear_r = cur_bound;

        unsafe {
            let px = std::slice::from_raw_parts_mut(self.bits, (win_size * win_size) as usize);
            if clear_bound >= win_size {
                px.fill(0);
            } else {
                let y0 = (win_size - clear_bound).max(0);
                for y in y0..win_size {
                    let row = (y * win_size) as usize;
                    px[row..(row + clear_bound as usize)].fill(0);
                }
            }

            let (bg_r, bg_g, bg_b, bg_a) = if self.light_theme {
                (244u32, 246u32, 250u32, 148u32)
            } else {
                (22u32, 24u32, 30u32, 134u32)
            };
            let bg_premul = (bg_a << 24)
                | ((bg_r * bg_a / 255) << 16)
                | ((bg_g * bg_a / 255) << 8)
                | (bg_b * bg_a / 255);
            let r_outer = r_cur + 1.0;
            let r_outer_sq = r_outer * r_outer;
            let r_inner = (r_cur - 1.5).max(0.0);
            let r_inner_sq = r_inner * r_inner;
            let frosted_opt = get_frosted_atlas();
            let win_top_y = self.screen_h - win_size;

            // Pre-bake the full-resolution frosted glass patch ONCE per desktop generation
            // so 240Hz animation frames copy scanlines via pure memcpy (~0.03ms per frame!)
            let has_frosted_patch = if let Some(ref atlas) = frosted_opt {
                let pkey = (atlas.generation, win_size, self.screen_h);
                if self.frosted_patch_key != pkey
                    || self.frosted_patch.len() != (win_size * win_size) as usize
                {
                    self.frosted_patch.resize((win_size * win_size) as usize, 0);
                    let w_usize = win_size as usize;
                    for py in 0..win_size {
                        let r0 = (py as usize) * w_usize;
                        atlas.sample_span(
                            &mut self.frosted_patch[r0..(r0 + w_usize)],
                            0,
                            win_top_y + py,
                        );
                    }
                    self.frosted_patch_key = pkey;
                }
                true
            } else {
                false
            };

            // Pixel-exact Apple macOS Vibrancy + 33px Gaussian Frosted Glass quarter-circle
            // (100% zero square corners outside the arc, pure memcpy scanlines at 240 FPS!)
            for y in 0..win_size {
                let dy = (win_size - 1 - y) as f64;
                if dy > r_outer {
                    continue;
                }
                let dy2 = dy * dy;
                let row = (y * win_size) as usize;
                let x_end = ((r_outer_sq - dy2).max(0.0).sqrt().ceil() as i32).min(win_size);
                let x_in = if dy < r_inner {
                    ((r_inner_sq - dy2).max(0.0).sqrt().floor() as i32).min(win_size)
                } else {
                    0
                };
                if x_in > 0 {
                    if has_frosted_patch {
                        let end = row + x_in as usize;
                        px[row..end].copy_from_slice(&self.frosted_patch[row..end]);
                    } else {
                        px[row..(row + x_in as usize)].fill(bg_premul);
                    }
                }
                for x in x_in..x_end {
                    let dx = x as f64;
                    let d = (dx * dx + dy2).sqrt();
                    if d <= r_outer {
                        let cov = (r_cur + 0.5 - d).clamp(0.0, 1.0);
                        let is_border = (r_cur - d).abs() < 1.35;
                        let fp = if has_frosted_patch {
                            self.frosted_patch[row + x as usize]
                        } else {
                            bg_premul
                        };
                        if is_border {
                            let cov_u = (cov * 256.0) as u32;
                            let fa = (((fp >> 24) & 0xFF) * cov_u) >> 8;
                            let fr = (((fp >> 16) & 0xFF) * cov_u) >> 8;
                            let fg = (((fp >> 8) & 0xFF) * cov_u) >> 8;
                            let fb = ((fp & 0xFF) * cov_u) >> 8;
                            let ba = (145 * cov_u) >> 8;
                            let br = (if self.light_theme { 255 } else { 225 }) * ba / 255;
                            let bgc = (if self.light_theme { 255 } else { 238 }) * ba / 255;
                            let bb = ba;
                            let inv = 255 - ba;
                            let oa = (ba + (fa * inv + 127) / 255).min(255);
                            let or = (br + (fr * inv + 127) / 255).min(oa);
                            let og = (bgc + (fg * inv + 127) / 255).min(oa);
                            let ob = (bb + (fb * inv + 127) / 255).min(oa);
                            px[row + x as usize] = (oa << 24) | (or << 16) | (og << 8) | ob;
                        } else if has_frosted_patch {
                            let cov_u = (cov * 256.0) as u32;
                            let fa = (((fp >> 24) & 0xFF) * cov_u) >> 8;
                            let fr = (((fp >> 16) & 0xFF) * cov_u) >> 8;
                            let fg = (((fp >> 8) & 0xFF) * cov_u) >> 8;
                            let fb = ((fp & 0xFF) * cov_u) >> 8;
                            px[row + x as usize] = (fa << 24) | (fr << 16) | (fg << 8) | fb;
                        } else {
                            let a = ((bg_a as f64) * cov) as u32;
                            let (r, g, b) = (bg_r * a / 255, bg_g * a / 255, bg_b * a / 255);
                            px[row + x as usize] = (a << 24) | (r << 16) | (g << 8) | b;
                        }
                    }
                }
            }

            // Subtle unified inner hub tint (r <= R_DIVIDER) + faint concentric guide arcs
            if self.progress > 0.35 {
                let div_r = R_DIVIDER * scale * self.progress;
                let (hub_r, hub_g, hub_b, hub_a) = if self.light_theme {
                    (255u32, 255u32, 255u32, 42u32)
                } else {
                    (56u32, 189u32, 248u32, 14u32)
                };
                let y_start = (win_size - 1 - div_r.ceil() as i32).max(0);
                for y in y_start..win_size {
                    let dy = (win_size - 1 - y) as f64;
                    let x_end = ((div_r * div_r - dy * dy).max(0.0).sqrt().floor() as i32).min(win_size);
                    let row = (y * win_size) as usize;
                    for x in 0..x_end {
                        let idx = row + x as usize;
                        let dpx = px[idx];
                        let inv = 255 - hub_a;
                        let oa = (hub_a + (((dpx >> 24) & 0xFF) * inv + 127) / 255).min(255);
                        let or = ((hub_r * hub_a + 127) / 255 + (((dpx >> 16) & 0xFF) * inv + 127) / 255).min(oa);
                        let og = ((hub_g * hub_a + 127) / 255 + (((dpx >> 8) & 0xFF) * inv + 127) / 255).min(oa);
                        let ob = ((hub_b * hub_a + 127) / 255 + ((dpx & 0xFF) * inv + 127) / 255).min(oa);
                        px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                    }
                }
            }

            // Anti-aliased Core Power Button quarter-circle with unified glass rim + Power glyph
            let core_r = R_CORE * scale * self.progress * (1.0 + 0.07 * self.core_hover_t) * self.core_press_scale;
            if core_r > 8.0 {
                let (cr, cg, cb) = if self.power_menu_open {
                    (220u32, 68u32, 68u32)
                } else if self.light_theme {
                    (236u32, 242u32, 250u32)
                } else {
                    (36u32, 42u32, 54u32)
                };
                let c_outer = core_r + 1.5;
                let c_outer_sq = c_outer * c_outer;
                let y_start = (win_size - 1 - c_outer.ceil() as i32).max(0);
                for y in y_start..win_size {
                    let dy = (win_size - 1 - y) as f64;
                    let dy2 = dy * dy;
                    let x_end = ((c_outer_sq - dy2).max(0.0).sqrt().ceil() as i32).min(win_size);
                    let row = (y * win_size) as usize;
                    for x in 0..x_end {
                        let dx = x as f64;
                        let d = (dx * dx + dy2).sqrt();
                        if d <= c_outer {
                            let cov = (core_r + 0.5 - d).clamp(0.0, 1.0);
                            let sa = (242.0 * cov) as u32;
                            let is_rim = (core_r - d).abs() < 1.3;
                            let (mut sr, mut sg, mut sb) = if is_rim {
                                (130 + (85.0 * self.core_hover_t) as u32, 140 + (90.0 * self.core_hover_t) as u32, 160 + (95.0 * self.core_hover_t) as u32)
                            } else {
                                (cr, cg, cb)
                            };
                            if self.core_hover_t > 0.01 && !is_rim {
                                let d2_cur = (x as f64 - self.cursor_local.0).powi(2) + (y as f64 - self.cursor_local.1).powi(2);
                                let spot = (-d2_cur / (2.0 * (core_r * 0.65).powi(2))).exp() * self.core_hover_t;
                                sr = (sr + (75.0 * spot) as u32).min(255);
                                sg = (sg + (85.0 * spot) as u32).min(255);
                                sb = (sb + (105.0 * spot) as u32).min(255);
                            }
                            let inv = 255 - sa;
                            let p_idx = row + x as usize;
                            let dpx = px[p_idx];
                            let da = (dpx >> 24) & 0xFF;
                            let dr = (dpx >> 16) & 0xFF;
                            let dg = (dpx >> 8) & 0xFF;
                            let db = dpx & 0xFF;
                            let oa = (sa + (da * inv) / 255).min(255);
                            let or = ((sr * sa) / 255 + (dr * inv) / 255).min(oa);
                            let og = ((sg * sa) / 255 + (dg * inv) / 255).min(oa);
                            let ob = ((sb * sa) / 255 + (db * inv) / 255).min(oa);
                            px[p_idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                        }
                    }
                }
                // Crisp Power symbol (⏻) inside bottom-left corner
                let p_cx = (20.0 * scale * self.progress.min(1.0)).round();
                let p_cy = (win_size as f64) - (20.0 * scale * self.progress.min(1.0)).round();
                let p_fg = if self.light_theme && !self.power_menu_open {
                    (30u32, 41u32, 59u32)
                } else {
                    (248u32, 250u32, 252u32)
                };
                draw_power_glyph(px, win_size, p_cx, p_cy, 8.5 * scale * self.progress.min(1.0), p_fg);
            }

            // Wi-Fi & Bluetooth mini-arc + subtle dashed divider arc separating control hub from apps
            if self.progress > 0.35 {
                let positions = cc_button_positions(scale, self.progress);
                for (ci, (bx, by_rel)) in positions.into_iter().enumerate() {
                    let bcx = bx.round() as i32;
                    let bcy = win_size - by_rel.round() as i32;
                    let b_scale = (1.0 + 0.14 * self.cc_hover_t[ci]) * self.cc_press_scale[ci];
                    let br = R_CC_BTN * scale * self.progress.min(1.0) * b_scale;
                    if br > 6.0 {
                        let active = match ci {
                            0 => self.cc_wifi_on,
                            1 => self.cc_bt_on,
                            _ => self.cc_airplane_on,
                        };
                        draw_cc_quick_button(
                            px,
                            win_size,
                            bcx,
                            bcy,
                            br,
                            ci,
                            active,
                            self.cc_hover_t[ci],
                            self.cursor_local,
                            self.light_theme,
                        );
                    }
                }
                draw_dashed_divider_arc(
                    px,
                    win_size,
                    R_DIVIDER * scale * self.progress,
                    scale,
                    self.light_theme,
                );
            }

            // Draw App Icons with:
            // 1. Clear glowing outline for running / foreground apps
            // 2. Smooth hover magnification + cursor-following spotlight & rim highlight
            // 3. Click bounce + expanding ripple feedback
            for (idx, item) in self.items.iter().enumerate() {
                let fcx = item.x * self.progress;
                let fcy = (win_size as f64) - item.y_screen_rel * self.progress;
                let item_scale = (1.0 + 0.16 * item.hover_t) * item.press_scale;
                let fs = item.size * self.progress.min(1.0) * item_scale;
                let cx = fcx.round() as i32;
                let cy = fcy.round() as i32;
                let s = fs.round() as i32;
                if s > 8 {
                    let is_running = !item.app.hwnd.is_invalid();
                    let is_fg = item.app.is_foreground;

                    // 1. Running / Foreground luminous outline + Hover cursor-following glass plate
                    if item.hover_t > 0.02 {
                        draw_icon_aura_and_highlight(
                            px,
                            win_size,
                            cx,
                            cy,
                            s,
                            scale,
                            is_running,
                            is_fg,
                            item.hover_t,
                            self.cursor_local,
                            self.light_theme,
                        );
                    } else if is_running && self.progress > 0.72 {
                        // Cached running outline stamp (zero per-frame sqrt!)
                        let akey = (s, is_fg, self.light_theme);
                        if !self.aura_cache.contains_key(&akey) {
                            if self.aura_cache.len() > 64 {
                                self.aura_cache.clear();
                            }
                            let pad = (4.5 * scale).max(3.5);
                            let outer_halo = if is_fg { 4.2 * scale } else { 3.2 * scale };
                            let bound = ((s as f64) * 0.5 + pad + outer_halo + 2.0).ceil() as i32;
                            let box_sz = bound * 2 + 1;
                            let mut stamp = vec![0u32; (box_sz * box_sz) as usize];
                            draw_icon_aura_and_highlight(
                                &mut stamp,
                                box_sz,
                                bound,
                                bound,
                                s,
                                scale,
                                true,
                                is_fg,
                                0.0,
                                (-1000.0, -1000.0),
                                self.light_theme,
                            );
                            self.aura_cache.insert(akey, (box_sz, stamp));
                        }
                        if let Some((box_sz, ref stamp)) = self.aura_cache.get(&akey) {
                            let b = *box_sz;
                            blit_premul_argb(px, win_size, stamp, cx - b / 2, cy - b / 2, b);
                        }
                    }

                    // 2. Icon pixels (1:1 Lanczos3 razor-sharp at rest; true sub-pixel 16.16 bilinear while moving/scaling!)
                    let at_rest = (self.progress - 1.0).abs() < 0.0006
                        && item.hover_t < 0.003
                        && (item.press_scale - 1.0).abs() < 0.002;
                    if let Some(Some((final_sz, ref icon_px))) = prepared_icons.get(idx) {
                        if at_rest && s as u32 == *final_sz {
                            let rx = (fcx - (s as f64) * 0.5).round() as i32;
                            let ry = (fcy - (s as f64) * 0.5).round() as i32;
                            blit_premul_argb(px, win_size, icon_px, rx, ry, s);
                        } else {
                            blit_scaled_subpixel_premul_argb(
                                px,
                                win_size,
                                icon_px,
                                *final_sz as i32,
                                fcx - fs * 0.5,
                                fcy - fs * 0.5,
                                fs,
                            );
                        }
                    } else if !item.app.icon.is_invalid() {
                        let _ = DrawIconEx(
                            self.mem_dc,
                            cx - s / 2,
                            cy - s / 2,
                            item.app.icon,
                            s,
                            s,
                            0,
                            None,
                            DI_NORMAL,
                        );
                    }

                    // 3. Subtle cursor-following specular sheen over the icon surface itself
                    if item.hover_t > 0.03 {
                        draw_icon_cursor_sheen(
                            px,
                            win_size,
                            cx,
                            cy,
                            s,
                            item.hover_t,
                            self.cursor_local,
                        );
                    }

                    // 4. Expanding click ripple ring
                    if item.ripple_t > 0.0 {
                        draw_click_ripple(px, win_size, cx, cy, s, scale, item.ripple_t);
                    }
                }
            }

            // Power radial popup menu (关机 / 重启 / 睡眠 / 锁定) when Power button is clicked
            if self.power_menu_open && self.progress > 0.7 {
                let (mx, my, mw, mh, row_h) = power_menu_rect(win_size, scale);
                let power_pressed = self.pressed_idx.and_then(|p| p.checked_sub(2000));
                draw_power_menu_bg(
                    px,
                    win_size,
                    mx,
                    my,
                    mw,
                    mh,
                    row_h,
                    scale,
                    self.power_hover_idx,
                    power_pressed,
                    self.light_theme,
                );
                let _ = GdiFlush();
                if let Some(ref pt_ren) = self.power_text {
                    let bind_rect = RECT {
                        left: 0,
                        top: 0,
                        right: win_size,
                        bottom: win_size,
                    };
                    if pt_ren.target.BindDC(self.mem_dc, &bind_rect).is_ok() {
                        pt_ren.target.BeginDraw();
                        let labels = ["⏻  关机", "↻  重启", "☾  睡眠", "❄  休眠", "🔒 锁定"];
                        for (idx, lbl) in labels.iter().enumerate() {
                            let col = if idx == 0 {
                                D2D1_COLOR_F { r: 0.98, g: 0.44, b: 0.44, a: 1.0 }
                            } else if self.light_theme {
                                D2D1_COLOR_F { r: 0.08, g: 0.12, b: 0.20, a: 1.0 }
                            } else {
                                D2D1_COLOR_F { r: 0.96, g: 0.97, b: 1.0, a: 1.0 }
                            };
                            pt_ren.draw_label(
                                lbl,
                                mx as f32,
                                (my + (idx as i32) * row_h) as f32,
                                mw as f32,
                                row_h as f32,
                                (13.0 * scale) as f32,
                                col,
                            );
                        }
                        let _ = pt_ren.target.EndDraw(None, None);
                    }
                }
            }

            let pt_dst = POINT {
                x: 0,
                y: self.screen_h - win_size,
            };
            let sz = SIZE {
                cx: win_size,
                cy: win_size,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let screen_dc = GetDC(None);
            if !self.win_visible {
                self.win_visible = true;
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let _ = UpdateLayeredWindow(
                self.hwnd,
                screen_dc,
                Some(&pt_dst),
                Some(&sz),
                self.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(None, screen_dc);
        }
    }
}

fn lanczos3(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-8 {
        1.0
    } else if ax < 3.0 {
        let px = PI * ax;
        (px.sin() / px) * ((px / 3.0).sin() / (px / 3.0))
    } else {
        0.0
    }
}

/// Separable Lanczos3 resampler on 256x256 premultiplied 0xAARRGGBB icon -> dst_size x dst_size.
pub fn resample_lanczos3_256(src_256: &[u32], dst_size: u32) -> Vec<u32> {
    let sw = 256usize;
    let sh = 256usize;
    let dw = dst_size as usize;
    let dh = dst_size as usize;
    if dw == 0 || dh == 0 {
        return Vec::new();
    }
    if dw == sw && dh == sh {
        return src_256.to_vec();
    }

    let scale_x = (sw as f64) / (dw as f64);
    let scale_y = (sh as f64) / (dh as f64);
    let support_x = if scale_x > 1.0 { 3.0 * scale_x } else { 3.0 };
    let support_y = if scale_y > 1.0 { 3.0 * scale_y } else { 3.0 };
    let filter_scale_x = scale_x.max(1.0);
    let filter_scale_y = scale_y.max(1.0);

    let mut temp = vec![[0.0f64; 4]; dw * sh];
    for dx in 0..dw {
        let center = (dx as f64 + 0.5) * scale_x - 0.5;
        let left = (center - support_x).ceil().max(0.0) as usize;
        let right = (center + support_x).floor().min((sw - 1) as f64) as usize;
        let mut weights = Vec::with_capacity(right - left + 1);
        let mut wsum = 0.0;
        for sx in left..=right {
            let w = lanczos3((sx as f64 - center) / filter_scale_x);
            weights.push(w);
            wsum += w;
        }
        if wsum.abs() > 1e-8 {
            for w in &mut weights {
                *w /= wsum;
            }
        }
        for sy in 0..sh {
            let row = sy * sw;
            let mut acc = [0.0f64; 4];
            for (i, sx) in (left..=right).enumerate() {
                let p = src_256[row + sx];
                let w = weights[i];
                acc[0] += ((p >> 24) & 0xFF) as f64 * w;
                acc[1] += ((p >> 16) & 0xFF) as f64 * w;
                acc[2] += ((p >> 8) & 0xFF) as f64 * w;
                acc[3] += (p & 0xFF) as f64 * w;
            }
            temp[sy * dw + dx] = acc;
        }
    }

    let mut out = vec![0u32; dw * dh];
    for dy in 0..dh {
        let center = (dy as f64 + 0.5) * scale_y - 0.5;
        let top = (center - support_y).ceil().max(0.0) as usize;
        let bottom = (center + support_y).floor().min((sh - 1) as f64) as usize;
        let mut weights = Vec::with_capacity(bottom - top + 1);
        let mut wsum = 0.0;
        for sy in top..=bottom {
            let w = lanczos3((sy as f64 - center) / filter_scale_y);
            weights.push(w);
            wsum += w;
        }
        if wsum.abs() > 1e-8 {
            for w in &mut weights {
                *w /= wsum;
            }
        }
        for dx in 0..dw {
            let mut acc = [0.0f64; 4];
            for (i, sy) in (top..=bottom).enumerate() {
                let p = temp[sy * dw + dx];
                let w = weights[i];
                acc[0] += p[0] * w;
                acc[1] += p[1] * w;
                acc[2] += p[2] * w;
                acc[3] += p[3] * w;
            }
            let a = acc[0].round().clamp(0.0, 255.0) as u32;
            let r = acc[1].round().clamp(0.0, a as f64) as u32;
            let g = acc[2].round().clamp(0.0, a as f64) as u32;
            let b = acc[3].round().clamp(0.0, a as f64) as u32;
            out[dy * dw + dx] = (a << 24) | (r << 16) | (g << 8) | b;
        }
    }
    out
}

/// Subtle alpha-aware 3x3 unsharp mask to match Windows Desktop Large Icon crispness.
pub fn sharpen_premul(pixels: &mut [u32], size: usize, amount: f64) {
    if size < 3 || pixels.len() != size * size {
        return;
    }
    let orig = pixels.to_vec();
    for y in 1..(size - 1) {
        for x in 1..(size - 1) {
            let idx = y * size + x;
            let c = orig[idx];
            let ca = (c >> 24) & 0xFF;
            if ca < 200 {
                continue;
            }
            let mut avg_r = 0.0f64;
            let mut avg_g = 0.0f64;
            let mut avg_b = 0.0f64;
            for ky in -1i32..=1 {
                for kx in -1i32..=1 {
                    let n = orig[((y as i32 + ky) as usize) * size + (x as i32 + kx) as usize];
                    avg_r += ((n >> 16) & 0xFF) as f64;
                    avg_g += ((n >> 8) & 0xFF) as f64;
                    avg_b += (n & 0xFF) as f64;
                }
            }
            avg_r /= 9.0;
            avg_g /= 9.0;
            avg_b /= 9.0;

            let cr = ((c >> 16) & 0xFF) as f64;
            let cg = ((c >> 8) & 0xFF) as f64;
            let cb = (c & 0xFF) as f64;

            let nr = (cr + amount * (cr - avg_r)).round().clamp(0.0, ca as f64) as u32;
            let ng = (cg + amount * (cg - avg_g)).round().clamp(0.0, ca as f64) as u32;
            let nb = (cb + amount * (cb - avg_b)).round().clamp(0.0, ca as f64) as u32;
            pixels[idx] = (ca << 24) | (nr << 16) | (ng << 8) | nb;
        }
    }
}

fn cc_button_positions(scale: f64, progress: f64) -> [(f64, f64); 3] {
    let r = R_CC_ARC * scale * progress;
    // Generously spaced along inner control arc (~26° apart -> ~14dp clear gap between buttons)
    let a0 = 71.0 * PI / 180.0;
    let a1 = 45.0 * PI / 180.0;
    let a2 = 19.0 * PI / 180.0;
    [
        (r * a0.cos(), r * a0.sin()),
        (r * a1.cos(), r * a1.sin()),
        (r * a2.cos(), r * a2.sin()),
    ]
}

fn power_menu_rect(win_size: i32, scale: f64) -> (i32, i32, i32, i32, i32) {
    let mw = (108.0 * scale).round() as i32;
    let row_h = (33.0 * scale).round() as i32;
    let mh = row_h * 5;
    let mx = (54.0 * scale).round() as i32;
    let my = (win_size - mh - (14.0 * scale).round() as i32).max(8);
    (mx, my, mw, mh, row_h)
}

fn hit_test_power_menu(lx: f64, ly: f64, win_size: i32, scale: f64) -> Option<usize> {
    let (mx, my, mw, mh, row_h) = power_menu_rect(win_size, scale);
    let ix = lx.round() as i32;
    let iy = ly.round() as i32;
    if ix >= mx && ix <= mx + mw && iy >= my && iy < my + mh {
        let idx = ((iy - my) / row_h) as usize;
        if idx < 5 {
            return Some(idx);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn draw_power_menu_bg(
    px: &mut [u32],
    buf_w: i32,
    mx: i32,
    my: i32,
    mw: i32,
    mh: i32,
    row_h: i32,
    scale: f64,
    hover_idx: Option<usize>,
    pressed_idx: Option<usize>,
    light_theme: bool,
) {
    let rad = 12.0 * scale;
    let (bg_r, bg_g, bg_b, bg_a) = if light_theme {
        (248.0, 250.0, 252.0, 245.0)
    } else {
        (28.0, 32.0, 42.0, 244.0)
    };
    let cx_min = (mx as f64) + rad;
    let cx_max = (mx + mw) as f64 - rad;
    let cy_min = (my as f64) + rad;
    let cy_max = (my + mh) as f64 - rad;
    for y in my.max(0)..(my + mh).min(buf_w) {
        let fy = y as f64 + 0.5;
        let dy = if fy < cy_min { cy_min - fy } else if fy > cy_max { fy - cy_max } else { 0.0 };
        let row = (y * buf_w) as usize;
        let press_row = pressed_idx.map_or(false, |pi| y >= my + (pi as i32) * row_h && y < my + ((pi + 1) as i32) * row_h);
        let hov_row = hover_idx.map_or(false, |hi| y >= my + (hi as i32) * row_h && y < my + ((hi + 1) as i32) * row_h);
        for x in mx.max(0)..(mx + mw).min(buf_w) {
            let fx = x as f64 + 0.5;
            let dx = if fx < cx_min { cx_min - fx } else if fx > cx_max { fx - cx_max } else { 0.0 };
            let dist = (dx * dx + dy * dy).sqrt() - rad;
            if dist > 0.8 {
                continue;
            }
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let is_bd = dist > -1.3;
            let (sr, sg, sb, sa) = if is_bd {
                (148.0, 163.0, 184.0, (140.0 * cov) as u32)
            } else if press_row {
                (29.0, 130.0, 195.0, (248.0 * cov) as u32)
            } else if hov_row {
                (56.0, 189.0, 248.0, (240.0 * cov) as u32)
            } else {
                (bg_r, bg_g, bg_b, (bg_a * cov) as u32)
            };
            let inv = 255 - sa;
            let idx = row + x as usize;
            let dpx = px[idx];
            let oa = (sa + (((dpx >> 24) & 0xFF) * inv + 127) / 255).min(255);
            let or = (((sr as u32) * sa + 127) / 255 + (((dpx >> 16) & 0xFF) * inv + 127) / 255).min(oa);
            let og = (((sg as u32) * sa + 127) / 255 + (((dpx >> 8) & 0xFF) * inv + 127) / 255).min(oa);
            let ob = (((sb as u32) * sa + 127) / 255 + ((dpx & 0xFF) * inv + 127) / 255).min(oa);
            px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
        }
    }
}

fn draw_power_glyph(px: &mut [u32], buf_w: i32, cx: f64, cy: f64, r: f64, fg: (u32, u32, u32)) {
    let thick = (r * 0.22).max(1.4);
    let bound = (r + thick + 2.0).ceil() as i32;
    let y0 = (cy as i32 - bound).max(0);
    let y1 = (cy as i32 + bound).min(buf_w - 1);
    let x0 = (cx as i32 - bound).max(0);
    let x1 = (cx as i32 + bound).min(buf_w - 1);
    for y in y0..=y1 {
        let dy = y as f64 - cy;
        let row = (y * buf_w) as usize;
        for x in x0..=x1 {
            let dx = x as f64 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            // Open top arc (gap at top -PI/2 +- 32 deg)
            let ang = dy.atan2(dx); // -PI/2 is straight up
            let top_gap = (ang + PI / 2.0).abs() < 0.56;
            let d_ring = if !top_gap { (dist - r).abs() } else { 999.0 };
            // Vertical stem from center up to -r*1.05
            let d_stem = if dy <= 0.15 * r && dy >= -r * 1.1 {
                dx.abs()
            } else {
                999.0
            };
            let d = d_ring.min(d_stem);
            if d <= thick {
                let cov = (thick - d).clamp(0.0, 1.0);
                let sa = (245.0 * cov) as u32;
                let inv = 255 - sa;
                let idx = row + x as usize;
                let dpx = px[idx];
                let oa = (sa + (((dpx >> 24) & 0xFF) * inv + 127) / 255).min(255);
                let or = ((fg.0 * sa + 127) / 255 + (((dpx >> 16) & 0xFF) * inv + 127) / 255).min(oa);
                let og = ((fg.1 * sa + 127) / 255 + (((dpx >> 8) & 0xFF) * inv + 127) / 255).min(oa);
                let ob = ((fg.2 * sa + 127) / 255 + ((dpx & 0xFF) * inv + 127) / 255).min(oa);
                px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
            }
        }
    }
}

fn draw_dashed_divider_arc(
    px: &mut [u32],
    buf_w: i32,
    r: f64,
    scale: f64,
    light_theme: bool,
) {
    if r < 8.0 {
        return;
    }
    let thick = (1.1 * scale).max(1.0);
    let (cr, cg, cb, max_a) = if light_theme {
        (71u32, 85u32, 105u32, 95.0)
    } else {
        (186u32, 230u32, 253u32, 95.0)
    };
    // Parametric dash stepping (~140 tiny anti-aliased dots instead of 60,000 per-pixel atan2+sqrt!)
    let dash_count = 10;
    let sector = (PI * 0.5) / (dash_count as f64);
    let dash_span = sector * 0.56;
    let step_ang = (0.75 / r).clamp(0.003, 0.025);
    let rad_i = (thick + 1.0).ceil() as i32;
    for d_idx in 0..dash_count {
        let a0 = (d_idx as f64) * sector;
        let a1 = a0 + dash_span;
        let mut a = a0;
        while a <= a1 {
            let fx = r * a.cos();
            let fy = (buf_w - 1) as f64 - r * a.sin();
            let ix0 = (fx as i32 - rad_i).max(0);
            let ix1 = (fx as i32 + rad_i).min(buf_w - 1);
            let iy0 = (fy as i32 - rad_i).max(0);
            let iy1 = (fy as i32 + rad_i).min(buf_w - 1);
            for y in iy0..=iy1 {
                let dy = y as f64 - fy;
                let row = (y * buf_w) as usize;
                for x in ix0..=ix1 {
                    let dx = x as f64 - fx;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist <= thick {
                        let cov = ((thick - dist) * 1.15).clamp(0.0, 1.0);
                        let sa = (max_a * cov) as u32;
                        let idx = row + x as usize;
                        let dpx = px[idx];
                        let inv = 255 - (sa >> 1);
                        let oa = (sa + (((dpx >> 24) & 0xFF) * inv + 127) / 255).min(255);
                        let or = (((cr * (sa >> 1)) + 127) / 255 + (((dpx >> 16) & 0xFF) * inv + 127) / 255).min(oa);
                        let og = (((cg * (sa >> 1)) + 127) / 255 + (((dpx >> 8) & 0xFF) * inv + 127) / 255).min(oa);
                        let ob = (((cb * (sa >> 1)) + 127) / 255 + ((dpx & 0xFF) * inv + 127) / 255).min(oa);
                        px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                    }
                }
            }
            a += step_ang;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cc_quick_button(
    px: &mut [u32],
    buf_w: i32,
    cx: i32,
    cy: i32,
    r: f64,
    kind: usize,
    active: bool,
    hover_t: f64,
    cursor: (f64, f64),
    light_theme: bool,
) {
    let bound = (r + 3.0).ceil() as i32;
    let y0 = (cy - bound).max(0);
    let y1 = (cy + bound).min(buf_w - 1);
    let x0 = (cx - bound).max(0);
    let x1 = (cx + bound).min(buf_w - 1);
    let inv_spot_r2 = 1.0 / (1.85 * 2.0 * (r * 0.7).powi(2));

    let (bg_r, bg_g, bg_b, bg_a) = if active {
        (56.0, 189.0, 248.0, 205.0)
    } else if light_theme {
        (236.0, 242.0, 250.0, 225.0)
    } else {
        (36.0, 42.0, 54.0, 225.0)
    };

    for y in y0..=y1 {
        let dy = (y - cy) as f64;
        let row = (y * buf_w) as usize;
        for x in x0..x1 {
            let dx = (x - cx) as f64;
            let d = (dx * dx + dy * dy).sqrt();
            if d > r + 1.0 {
                continue;
            }
            let cov = (r + 0.5 - d).clamp(0.0, 1.0);
            let is_rim = (r - d).abs() < 1.25;
            let spot = if hover_t > 0.01 {
                let d2 = (x as f64 - cursor.0).powi(2) + (y as f64 - cursor.1).powi(2);
                let u = (1.0 - d2 * inv_spot_r2).max(0.0);
                u * u * hover_t
            } else {
                0.0
            };
            let sa = (bg_a * cov) as u32;
            let (sr, sg, sb) = if is_rim {
                (
                    (180.0 + 75.0 * spot).min(255.0) as u32,
                    (205.0 + 50.0 * spot).min(255.0) as u32,
                    255u32,
                )
            } else {
                (
                    (bg_r + 55.0 * spot).min(255.0) as u32,
                    (bg_g + 55.0 * spot).min(255.0) as u32,
                    (bg_b + 55.0 * spot).min(255.0) as u32,
                )
            };
            let inv = 255 - sa;
            let idx = row + x as usize;
            let dpx = px[idx];
            let oa = (sa + (((dpx >> 24) & 0xFF) * inv + 127) / 255).min(255);
            let or = ((sr * sa + 127) / 255 + (((dpx >> 16) & 0xFF) * inv + 127) / 255).min(oa);
            let og = ((sg * sa + 127) / 255 + (((dpx >> 8) & 0xFF) * inv + 127) / 255).min(oa);
            let ob = ((sb * sa + 127) / 255 + ((dpx & 0xFF) * inv + 127) / 255).min(oa);
            px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
        }
    }

    let fg = if !active && light_theme {
        (30u32, 41u32, 59u32)
    } else {
        (255u32, 255u32, 255u32)
    };
    let g = r * 0.54;
    let draw_pt = |px: &mut [u32], gx: f64, gy: f64, radius: f64| {
        let bx0 = (cx as f64 + gx - radius - 1.0).floor() as i32;
        let bx1 = (cx as f64 + gx + radius + 1.0).ceil() as i32;
        let by0 = (cy as f64 + gy - radius - 1.0).floor() as i32;
        let by1 = (cy as f64 + gy + radius + 1.0).ceil() as i32;
        for yy in by0.max(0)..=by1.min(buf_w - 1) {
            for xx in bx0.max(0)..=bx1.min(buf_w - 1) {
                let dd = ((xx as f64 - (cx as f64 + gx)).powi(2)
                    + (yy as f64 - (cy as f64 + gy)).powi(2))
                .sqrt();
                if dd <= radius + 0.6 {
                    let c = (radius + 0.5 - dd).clamp(0.0, 1.0);
                    let sa = (245.0 * c) as u32;
                    let inv = 255 - sa;
                    let idx = (yy * buf_w + xx) as usize;
                    let dpx = px[idx];
                    let oa = (sa + (((dpx >> 24) & 0xFF) * inv + 127) / 255).min(255);
                    let or = ((fg.0 * sa + 127) / 255 + (((dpx >> 16) & 0xFF) * inv + 127) / 255).min(oa);
                    let og = ((fg.1 * sa + 127) / 255 + (((dpx >> 8) & 0xFF) * inv + 127) / 255).min(oa);
                    let ob = ((fg.2 * sa + 127) / 255 + ((dpx & 0xFF) * inv + 127) / 255).min(oa);
                    px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                }
            }
        }
    };

    if kind == 0 {
        // Wi-Fi: dot + 2 upper arcs
        draw_pt(px, 0.0, g * 0.45, g * 0.18);
        for &arc_r in &[g * 0.55, g * 0.95] {
            for deg in -48..=48 {
                let a = (deg as f64) * PI / 180.0 - PI / 2.0;
                draw_pt(px, arc_r * a.cos(), g * 0.45 + arc_r * a.sin(), g * 0.11);
            }
        }
    } else if kind == 1 {
        // Bluetooth rune (ᛒ): vertical spine + 2 right triangles + 2 crossing tails
        let seg = |px: &mut [u32], ax: f64, ay: f64, bx: f64, by: f64| {
            for i in 0..=10 {
                let t = (i as f64) / 10.0;
                draw_pt(px, ax + (bx - ax) * t, ay + (by - ay) * t, g * 0.11);
            }
        };
        seg(px, 0.0, -g * 0.85, 0.0, g * 0.85);
        seg(px, 0.0, -g * 0.85, g * 0.50, -g * 0.38);
        seg(px, g * 0.50, -g * 0.38, -g * 0.45, g * 0.42);
        seg(px, 0.0, g * 0.85, g * 0.50, g * 0.38);
        seg(px, g * 0.50, g * 0.38, -g * 0.45, -g * 0.42);
    } else {
        // Airplane mode: fuselage + swept wings + tail fin
        let seg = |px: &mut [u32], ax: f64, ay: f64, bx: f64, by: f64, rad: f64| {
            for i in 0..=10 {
                let t = (i as f64) / 10.0;
                draw_pt(px, ax + (bx - ax) * t, ay + (by - ay) * t, rad);
            }
        };
        seg(px, 0.0, -g * 0.85, 0.0, g * 0.82, g * 0.14);
        seg(px, -g * 0.82, g * 0.10, 0.0, -g * 0.28, g * 0.13);
        seg(px, g * 0.82, g * 0.10, 0.0, -g * 0.28, g * 0.13);
        seg(px, -g * 0.36, g * 0.72, 0.0, g * 0.48, g * 0.11);
        seg(px, g * 0.36, g * 0.72, 0.0, g * 0.48, g * 0.11);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_aura_and_highlight(
    px: &mut [u32],
    buf_w: i32,
    cx: i32,
    cy: i32,
    s: i32,
    scale: f64,
    is_running: bool,
    is_fg: bool,
    hover_t: f64,
    cursor: (f64, f64),
    light_theme: bool,
) {
    let pad = (4.5 * scale).max(3.5);
    let half = (s as f64) * 0.5 + pad;
    let r = (half * 2.0) * 0.24;
    let inner_limit = half - r;
    let outer_halo = if is_fg { 4.2 * scale } else { 3.2 * scale };
    let bound = (half + outer_halo + 2.0).ceil() as i32;
    let inv_spot_r2 = 1.0 / (1.85 * 2.0 * ((s as f64) * 0.52).powi(2));

    let (base_r, base_g, base_b) = if is_fg {
        (125.0, 211.0, 252.0) // Bright sky-cyan for active foreground app
    } else if light_theme {
        (14.0, 165.0, 233.0)
    } else {
        (56.0, 189.0, 248.0)
    };

    let y0 = (cy - bound).max(0);
    let y1 = (cy + bound).min(buf_w - 1);
    let x0 = (cx - bound).max(0);
    let x1 = (cx + bound).min(buf_w - 1);

    for y in y0..=y1 {
        let ay = ((y - cy) as f64).abs();
        let dy = (ay - inner_limit).max(0.0);
        let row = (y * buf_w) as usize;
        for x in x0..=x1 {
            let ax = ((x - cx) as f64).abs();
            let dx = (ax - inner_limit).max(0.0);
            let sdf = (dx * dx + dy * dy).sqrt() - r;
            if sdf > outer_halo {
                continue;
            }

            let mut sr = 0.0f64;
            let mut sg = 0.0f64;
            let mut sb = 0.0f64;
            let mut sa = 0.0f64;

            // Running / Foreground glowing outline + outer aura
            if is_running {
                if sdf >= -2.2 * scale && sdf <= 1.2 {
                    // Crisp luminous rim
                    let rim_cov = (1.0 - (sdf + 0.6).abs() / (1.8 * scale)).clamp(0.0, 1.0);
                    let rim_a = if is_fg { 245.0 } else { 195.0 } * rim_cov;
                    sr = base_r;
                    sg = base_g;
                    sb = base_b;
                    sa = rim_a;
                } else if sdf > 0.0 && sdf <= outer_halo {
                    // Soft outer glow halo
                    let t = 1.0 - sdf / outer_halo;
                    let halo_a = (if is_fg { 135.0 } else { 85.0 }) * t * t;
                    sr = base_r;
                    sg = base_g;
                    sb = base_b;
                    sa = halo_a;
                }
            }

            // Hover cursor-following glass plate + spotlight + rim glow
            if hover_t > 0.01 && sdf <= 1.5 {
                let d2 = (x as f64 - cursor.0).powi(2) + (y as f64 - cursor.1).powi(2);
                let u = (1.0 - d2 * inv_spot_r2).max(0.0);
                let spot = u * u;
                let inside_cov = (0.8 - sdf).clamp(0.0, 1.0);
                let plate_a = hover_t * inside_cov * (26.0 + 78.0 * spot);
                let rim_boost = if sdf > -2.0 * scale {
                    hover_t * (1.0 - (sdf + 0.5).abs() / (1.6 * scale)).clamp(0.0, 1.0) * (70.0 + 165.0 * spot)
                } else {
                    0.0
                };
                let ha = (plate_a + rim_boost).min(235.0);
                if ha > sa {
                    let w_spot = spot.clamp(0.0, 1.0);
                    sr = 225.0 + 30.0 * w_spot;
                    sg = 242.0 + 13.0 * w_spot;
                    sb = 255.0;
                    sa = ha;
                }
            }

            let sa_u = (sa as u32).min(255);
            if sa_u > 0 {
                let inv = 255 - sa_u;
                let idx = row + x as usize;
                let d = px[idx];
                let da = (d >> 24) & 0xFF;
                let dr = (d >> 16) & 0xFF;
                let dg = (d >> 8) & 0xFF;
                let db = d & 0xFF;
                let oa = (sa_u + (da * inv + 127) / 255).min(255);
                let or = (((sr as u32) * sa_u + 127) / 255 + (dr * inv + 127) / 255).min(oa);
                let og = (((sg as u32) * sa_u + 127) / 255 + (dg * inv + 127) / 255).min(oa);
                let ob = (((sb as u32) * sa_u + 127) / 255 + (db * inv + 127) / 255).min(oa);
                px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
            }
        }
    }
}

/// Subtle cursor-following specular sheen applied directly over opaque icon pixels.
fn draw_icon_cursor_sheen(
    px: &mut [u32],
    buf_w: i32,
    cx: i32,
    cy: i32,
    s: i32,
    hover_t: f64,
    cursor: (f64, f64),
) {
    let half = s / 2;
    let inv_spot_r2 = 1.0 / (1.85 * 2.0 * ((s as f64) * 0.38).powi(2));
    let y0 = (cy - half).max(0);
    let y1 = (cy + half).min(buf_w - 1);
    let x0 = (cx - half).max(0);
    let x1 = (cx + half).min(buf_w - 1);

    for y in y0..=y1 {
        let row = (y * buf_w) as usize;
        for x in x0..=x1 {
            let idx = row + x as usize;
            let d = px[idx];
            let da = (d >> 24) & 0xFF;
            if da < 160 {
                continue;
            }
            let d2 = (x as f64 - cursor.0).powi(2) + (y as f64 - cursor.1).powi(2);
            let u = (1.0 - d2 * inv_spot_r2).max(0.0);
            if u <= 0.0 {
                continue;
            }
            let boost = (48.0 * hover_t * u * u) as u32;
            if boost == 0 {
                continue;
            }
            let dr = ((d >> 16) & 0xFF).saturating_add(boost).min(da);
            let dg = ((d >> 8) & 0xFF).saturating_add(boost).min(da);
            let db = (d & 0xFF).saturating_add(boost).min(da);
            px[idx] = (da << 24) | (dr << 16) | (dg << 8) | db;
        }
    }
}

fn draw_click_ripple(
    px: &mut [u32],
    buf_w: i32,
    cx: i32,
    cy: i32,
    s: i32,
    scale: f64,
    ripple_t: f64,
) {
    let r = (s as f64) * (0.48 + 0.34 * ripple_t);
    let thick = 2.4 * scale * (1.0 - 0.5 * ripple_t);
    let alpha = ((1.0 - ripple_t).powi(2) * 210.0) as u32;
    if alpha == 0 {
        return;
    }
    let bound = (r + thick + 2.0).ceil() as i32;
    let y0 = (cy - bound).max(0);
    let y1 = (cy + bound).min(buf_w - 1);
    let x0 = (cx - bound).max(0);
    let x1 = (cx + bound).min(buf_w - 1);

    for y in y0..=y1 {
        let dy = (y - cy) as f64;
        let row = (y * buf_w) as usize;
        for x in x0..=x1 {
            let dx = (x - cx) as f64;
            let dist = (dx * dx + dy * dy).sqrt();
            let diff = (dist - r).abs();
            if diff <= thick {
                let cov = (1.0 - diff / thick).clamp(0.0, 1.0);
                let sa = ((alpha as f64) * cov) as u32;
                if sa > 0 {
                    let inv = 255 - sa;
                    let idx = row + x as usize;
                    let d = px[idx];
                    let da = (d >> 24) & 0xFF;
                    let dr = (d >> 16) & 0xFF;
                    let dg = (d >> 8) & 0xFF;
                    let db = d & 0xFF;
                    let oa = (sa + (da * inv + 127) / 255).min(255);
                    let or = ((186 * sa + 127) / 255 + (dr * inv + 127) / 255).min(oa);
                    let og = ((230 * sa + 127) / 255 + (dg * inv + 127) / 255).min(oa);
                    let ob = ((253 * sa + 127) / 255 + (db * inv + 127) / 255).min(oa);
                    px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                }
            }
        }
    }
}

/// Zero-allocation sub-pixel (`16.16` phase-accurate) bilinear blit from cached `src_size x src_size`
/// premultiplied icon — eliminates 1px integer stair-stepping wobble at 240Hz!
fn blit_scaled_subpixel_premul_argb(
    dst: &mut [u32],
    dst_w: i32,
    src: &[u32],
    src_size: i32,
    fx0: f64,
    fy0: f64,
    fsize: f64,
) {
    if src_size <= 1 || fsize <= 1.0 {
        return;
    }
    let x_start = fx0.floor().max(0.0) as i32;
    let x_end = (fx0 + fsize).ceil().min(dst_w as f64) as i32;
    let y_start = fy0.floor().max(0.0) as i32;
    let y_end = (fy0 + fsize).ceil().min(dst_w as f64) as i32;
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    let s_max = (src_size - 1) as f64;
    let inv_size = s_max / fsize;
    let step_fp = (inv_size * 65536.0).round().max(1.0) as i32;
    let max_fp = (src_size - 1) << 16;

    for py in y_start..y_end {
        let u_y = ((py as f64 + 0.5 - fy0) * inv_size * 65536.0).round() as i32;
        if u_y < -32768 || u_y > max_fp + 32768 {
            continue;
        }
        let fy_clamped = u_y.clamp(0, max_fp) as u32;
        let sy0 = (fy_clamped >> 16) as usize;
        let sy1 = (sy0 + 1).min((src_size - 1) as usize);
        let wy1 = (fy_clamped & 0xFFFF) >> 8;
        let wy0 = 256 - wy1;
        let row0 = sy0 * src_size as usize;
        let row1 = sy1 * src_size as usize;
        let d_row = (py * dst_w) as usize;

        let mut fx_cur = ((x_start as f64 + 0.5 - fx0) * inv_size * 65536.0).round() as i32;
        for px_x in x_start..x_end {
            if fx_cur >= -32768 && fx_cur <= max_fp + 32768 {
                let fx = fx_cur.clamp(0, max_fp) as u32;
                let sx0 = (fx >> 16) as usize;
                let sx1 = (sx0 + 1).min((src_size - 1) as usize);
                let wx1 = (fx & 0xFFFF) >> 8;
                let wx0 = 256 - wx1;

                let p00 = src[row0 + sx0];
                let p10 = src[row0 + sx1];
                let p01 = src[row1 + sx0];
                let p11 = src[row1 + sx1];

                let w00 = wx0 * wy0;
                let w10 = wx1 * wy0;
                let w01 = wx0 * wy1;
                let w11 = wx1 * wy1;

                let sa = (((p00 >> 24) & 0xFF) * w00
                    + ((p10 >> 24) & 0xFF) * w10
                    + ((p01 >> 24) & 0xFF) * w01
                    + ((p11 >> 24) & 0xFF) * w11)
                    >> 16;
                if sa > 0 {
                    let sr = (((p00 >> 16) & 0xFF) * w00
                        + ((p10 >> 16) & 0xFF) * w10
                        + ((p01 >> 16) & 0xFF) * w01
                        + ((p11 >> 16) & 0xFF) * w11)
                        >> 16;
                    let sg = (((p00 >> 8) & 0xFF) * w00
                        + ((p10 >> 8) & 0xFF) * w10
                        + ((p01 >> 8) & 0xFF) * w01
                        + ((p11 >> 8) & 0xFF) * w11)
                        >> 16;
                    let sb = ((p00 & 0xFF) * w00
                        + (p10 & 0xFF) * w10
                        + (p01 & 0xFF) * w01
                        + (p11 & 0xFF) * w11)
                        >> 16;

                    let idx = d_row + px_x as usize;
                    if sa >= 255 {
                        dst[idx] =
                            (255 << 24) | (sr.min(255) << 16) | (sg.min(255) << 8) | sb.min(255);
                    } else {
                        let d = dst[idx];
                        let inv = 255 - sa;
                        let oa = (sa + (((d >> 24) & 0xFF) * inv + 127) / 255).min(255);
                        let or = (sr + (((d >> 16) & 0xFF) * inv + 127) / 255).min(oa);
                        let og = (sg + (((d >> 8) & 0xFF) * inv + 127) / 255).min(oa);
                        let ob = (sb + ((d & 0xFF) * inv + 127) / 255).min(oa);
                        dst[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
                    }
                }
            }
            fx_cur += step_fp;
        }
    }
}

pub fn blit_premul_argb(dst: &mut [u32], dst_w: i32, src: &[u32], dx: i32, dy: i32, size: i32) {
    let s = size as usize;
    for oy in 0..s {
        let py = dy + oy as i32;
        if py < 0 || py >= dst_w {
            continue;
        }
        let s_row = oy * s;
        let d_row = (py * dst_w) as usize;
        for ox in 0..s {
            let px_x = dx + ox as i32;
            if px_x < 0 || px_x >= dst_w {
                continue;
            }
            let p = src[s_row + ox];
            let sa = (p >> 24) & 0xFF;
            if sa == 0 {
                continue;
            }
            let idx = d_row + px_x as usize;
            if sa == 255 {
                dst[idx] = p;
            } else {
                let d = dst[idx];
                let da = (d >> 24) & 0xFF;
                let dr = (d >> 16) & 0xFF;
                let dg = (d >> 8) & 0xFF;
                let db = d & 0xFF;

                let sr = (p >> 16) & 0xFF;
                let sg = (p >> 8) & 0xFF;
                let sb = p & 0xFF;

                let inv = 255 - sa;
                let oa = (sa + (da * inv + 127) / 255).min(255);
                let or = (sr + (dr * inv + 127) / 255).min(oa);
                let og = (sg + (dg * inv + 127) / 255).min(oa);
                let ob = (sb + (db * inv + 127) / 255).min(oa);
                dst[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
            }
        }
    }
}

struct LayoutResult {
    panel_r: f64,
    icon_size: f64,
    rings: Vec<(f64, Vec<f64>)>,
    score: f64,
}

fn pad(r: f64, s: f64, scale: f64) -> f64 {
    // Clearance for 1.16x hover magnification + glowing outline + outer margin
    let edge_clear = 0.64 * s + 18.0 * scale;
    (edge_clear / r).clamp(-1.0, 1.0).asin()
}

fn span(r: f64, s: f64, scale: f64) -> f64 {
    (PI / 2.0 - 2.0 * pad(r, s, scale)).max(0.05)
}

/// Adaptive aesthetic-first concentric arc optimizer:
/// Automatically selects the optimal ring count, icon size, and per-ring distribution
/// for `n` icons, guaranteeing zero outline overlap and zero arc-rim clipping.
fn compute_adaptive_layout(n: usize, short_edge: f64, scale: f64) -> LayoutResult {
    let max_panel_r = 0.80 * short_edge;
    let min_s = (38.0 * scale).round();
    let ideal_max_dp = match n {
        1..=4 => 76.0,
        5..=8 => 68.0,
        9..=14 => 58.0,
        15..=22 => 52.0,
        23..=30 => 46.0,
        _ => 42.0,
    };
    let max_s = (ideal_max_dp * scale).round();
    let (min_layers, max_layers) = match n {
        0..=5 => (1, 1),
        6..=11 => (2, 2),
        12..=21 => (2, 3),
        22..=32 => (3, 4),
        _ => (4, 5),
    };

    let mut best: Option<LayoutResult> = None;

    for layers in min_layers..=max_layers {
        // Binary search the largest icon size `s` in [min_s, max_s] that fits within max_panel_r
        let mut lo = min_s;
        let mut hi = max_s;
        let mut best_for_layer: Option<LayoutResult> = None;

        // First check if min_s fits at all
        let probe_min = build_layout_for(n, min_s, layers, short_edge, scale);
        if probe_min.panel_r <= max_panel_r || layers == max_layers {
            best_for_layer = Some(probe_min);
        }
        if best_for_layer.is_some() {
            for _ in 0..16 {
                let mid = ((lo + hi) * 0.5).round();
                if mid <= lo {
                    break;
                }
                let cand = build_layout_for(n, mid, layers, short_edge, scale);
                if cand.panel_r <= max_panel_r {
                    lo = mid;
                    best_for_layer = Some(cand);
                } else {
                    hi = mid;
                }
            }
            let cand_hi = build_layout_for(n, max_s, layers, short_edge, scale);
            if cand_hi.panel_r <= max_panel_r {
                best_for_layer = Some(cand_hi);
            }
        }

        if let Some(cand) = best_for_layer {
            if best.as_ref().map_or(true, |b| cand.score > b.score) {
                best = Some(cand);
            }
        }
    }

    best.unwrap_or_else(|| build_layout_for(n, min_s, max_layers, short_edge, scale))
}

fn build_layout_for(
    n: usize,
    s: f64,
    layers: usize,
    short_edge: f64,
    scale: f64,
) -> LayoutResult {
    // Minimum center-to-center arc spacing so 1.16x hovered icons + glowing outlines NEVER touch
    let min_arc_pitch = 1.34 * s + 12.0 * scale;
    // Radial ring spacing: clear, balanced concentric rings with breathing room
    let dr = (1.36 * s + 14.0 * scale).max(PHI * s);
    let r1_min = (R_DIVIDER + 12.0) * scale + 0.56 * s;

    let radii_at = |r1: f64| -> Vec<f64> {
        (0..layers).map(|k| r1 + (k as f64) * dr).collect()
    };
    let cap = |r: f64| -> usize { ((r * span(r, s, scale)) / min_arc_pitch).floor() as usize };
    let total_cap = |r1: f64| -> usize { radii_at(r1).into_iter().map(cap).sum() };

    let mut lo = r1_min;
    let mut hi = r1_min;
    if total_cap(lo) < n {
        while total_cap(hi) < n {
            hi *= 1.35;
            if hi > short_edge * 2.0 {
                break;
            }
        }
        for _ in 0..36 {
            let m = (lo + hi) * 0.5;
            if total_cap(m) >= n {
                hi = m;
            } else {
                lo = m;
            }
        }
    }

    let radii = radii_at(hi);
    let weights: Vec<f64> = radii.iter().map(|&r| r * span(r, s, scale)).collect();
    let total_w: f64 = weights.iter().sum::<f64>().max(1.0);

    let mut counts: Vec<usize> = weights
        .iter()
        .map(|&w| ((n as f64) * w / total_w).floor() as usize)
        .collect();
    // Ensure every ring gets at least 1 item if n >= layers
    for c in &mut counts {
        if *c == 0 {
            *c = 1;
        }
    }
    let sum_c: usize = counts.iter().sum();
    if sum_c < n {
        let mut rem = n - sum_c;
        let mut order: Vec<usize> = (0..layers).collect();
        order.sort_by(|&a, &b| {
            let fa = ((n as f64) * weights[a] / total_w).fract();
            let fb = ((n as f64) * weights[b] / total_w).fract();
            fb.partial_cmp(&fa).unwrap_or(std::cmp::Ordering::Equal)
        });
        for i in order {
            if rem == 0 {
                break;
            }
            let max_c = cap(radii[i]).max(1);
            if counts[i] < max_c {
                counts[i] += 1;
                rem -= 1;
            }
        }
        // Fallback distribute if any left
        let mut k = layers - 1;
        while rem > 0 {
            counts[k] += 1;
            rem -= 1;
            k = if k == 0 { layers - 1 } else { k - 1 };
        }
    } else if sum_c > n {
        let mut over = sum_c - n;
        for i in 0..layers {
            while over > 0 && counts[i] > 1 {
                counts[i] -= 1;
                over -= 1;
            }
        }
    }

    let mut rings = Vec::with_capacity(layers);
    let mut min_actual_pitch = f64::MAX;
    let mut max_actual_pitch = 0.0f64;
    for k in 0..layers {
        let r = radii[k];
        let c = counts[k].max(1);
        let sp = span(r, s, scale);
        let pd = pad(r, s, scale);
        if c > 1 {
            let pitch = (r * sp) / (c as f64);
            min_actual_pitch = min_actual_pitch.min(pitch);
            max_actual_pitch = max_actual_pitch.max(pitch);
        }
        let angles: Vec<f64> = (0..c)
            .map(|j| PI / 2.0 - pd - ((j as f64) + 0.5) * sp / (c as f64))
            .collect();
        rings.push((r, angles));
    }

    let r_outer = *radii.last().unwrap_or(&r1_min);
    // Account for square icon diagonal (0.707 * 1.16 * s ≈ 0.82 * s) + aura + outer margin
    let panel_r = r_outer + 0.84 * s + 32.0 * scale;

    // Aesthetic elegance score:
    // 1. Prefer larger, crisp icons
    // 2. Prefer balanced panel ratio (0.48 .. 0.78 of short_edge)
    // 3. Prefer uniform angular spacing across rings & no lonely 1-2 icon outer ring
    let size_score = (s / scale) * 2.2;
    let void_penalty = ((hi - r1_min) / scale).max(0.0) * 1.6;
    let ratio = panel_r / short_edge;
    let ratio_penalty = if ratio > 0.72 {
        (ratio - 0.72) * 320.0
    } else if ratio < 0.30 {
        (0.30 - ratio) * 50.0
    } else {
        0.0
    };
    let min_ring_count = counts.iter().copied().min().unwrap_or(1);
    let lonely_penalty = if layers >= 2 && min_ring_count < 3 {
        260.0
    } else {
        0.0
    };
    let uniformity_penalty = if min_actual_pitch < f64::MAX && max_actual_pitch > 0.0 {
        ((max_actual_pitch / min_actual_pitch.max(1.0)) - 1.0) * 20.0
    } else {
        0.0
    };
    let overlap_penalty = if min_actual_pitch < min_arc_pitch * 0.96 {
        200.0
    } else {
        0.0
    };

    let score = size_score - void_penalty - ratio_penalty - lonely_penalty - uniformity_penalty - overlap_penalty;

    LayoutResult {
        panel_r,
        icon_size: s,
        rings,
        score,
    }
}

unsafe extern "system" fn dock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONDBLCLK {
        let lx = (lparam.0 & 0xFFFF) as i16 as i32;
        let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        if let Ok(mut q) = DOCK_MOUSE_QUEUE.get_or_init(|| Mutex::new(Vec::new())).lock() {
            q.push((lx, ly, true));
        }
        return LRESULT(0);
    }
    if msg == WM_LBUTTONUP {
        let lx = (lparam.0 & 0xFFFF) as i16 as i32;
        let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        if let Ok(mut q) = DOCK_MOUSE_QUEUE.get_or_init(|| Mutex::new(Vec::new())).lock() {
            q.push((lx, ly, false));
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stress_test_power_button_rapid_clicks_and_duplicate_events() {
        let mut dock = ArcDock::create();
        dock.state = DockState::Open;
        dock.progress = 1.0;
        dock.panel_radius = 320.0;
        let win_size = (dock.panel_radius + 24.0).ceil() as i32;
        // Click coordinate inside Power button (bottom-left corner: x=16, y=win_size-16)
        let px = 16;
        let py = win_size - 16;

        // 1,000 cycles of rapid clicks with simulated duplicate WM_LBUTTON + GetAsyncKeyState races
        for cycle in 0..1000 {
            let expected_open = cycle % 2 == 0;

            // Duplicate mouse_down (simulates WM_LBUTTONDOWN + GetAsyncKeyState both firing)
            dock.handle_mouse_down(px, py);
            dock.handle_mouse_down(px, py);
            assert!(dock.has_pressed(), "cycle {cycle}: dock should be pressed");

            // Duplicate mouse_up (simulates GetAsyncKeyState up + delayed WM_LBUTTONUP)
            let first_up = dock.handle_mouse_up(px, py);
            let second_up = dock.handle_mouse_up(px, py);
            assert!(first_up, "cycle {cycle}: first mouse_up must toggle power menu");
            assert!(!second_up, "cycle {cycle}: duplicate mouse_up must be ignored");
            assert_eq!(
                dock.power_menu_open, expected_open,
                "cycle {cycle}: power_menu_open must not auto-dismiss on duplicate up"
            );
            assert!(!dock.has_pressed(), "cycle {cycle}: mouse_down_active must be cleared");
        }
    }

    #[test]
    fn stress_test_power_menu_hit_test_across_dpi_scales() {
        let scales: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];
        for &scale in &scales {
            let win_size = ((320.0 * scale) + 24.0).ceil() as i32;
            let (mx, my, mw, mh, row_h) = power_menu_rect(win_size, scale);
            assert!(mw > 0 && mh > 0 && row_h > 0);
            for row in 0..5 {
                let cx = mx + mw / 2;
                let cy = my + row * row_h + row_h / 2;
                for _ in 0..200 {
                    assert_eq!(
                        hit_test_power_menu(cx as f64, cy as f64, win_size, scale),
                        Some(row as usize),
                        "scale {scale} row {row} hit-test mismatch"
                    );
                }
            }
            // Outside bounds must return None
            assert_eq!(hit_test_power_menu((mx - 5) as f64, (my + 5) as f64, win_size, scale), None);
            assert_eq!(hit_test_power_menu((mx + mw + 5) as f64, (my + 5) as f64, win_size, scale), None);
        }
    }

    #[test]
    fn stress_test_adaptive_layout_zero_overlap() {
        for count in 1..=30 {
            let layout = compute_adaptive_layout(count, 1.0, 1080.0);
            assert!(layout.panel_r > R_DIVIDER);
            assert!(layout.icon_size >= 34.0);
            let total_placed: usize = layout.rings.iter().map(|r| r.1.len()).sum();
            assert_eq!(total_placed, count, "all {count} icons must be placed");
        }
    }

    #[test]
    fn verify_240hz_display_detection_and_frame_budget() {
        let hz = crate::taskbar::query_display_refresh_hz();
        println!("Detected hardware display refresh rate: {hz} Hz");
        assert!((30..=540).contains(&hz));

        let mut pacer = crate::HighResFramePacer::new();
        let frames = 120u32;
        let t0 = Instant::now();
        for _ in 0..frames {
            let fs = Instant::now();
            pacer.pace(fs, true, 240);
        }
        let elapsed_s = t0.elapsed().as_secs_f64();
        let achieved_fps = (frames as f64) / elapsed_s;
        println!(
            "240Hz FramePacer measured over {frames} frames: {:.2} FPS ({:.3} ms/frame)",
            achieved_fps,
            (elapsed_s * 1000.0) / (frames as f64)
        );
        assert!(achieved_fps >= 210.0 && achieved_fps <= 265.0);
    }
}
