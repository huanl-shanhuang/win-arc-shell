use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SetFocus, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
    VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CreateWindowExW, DefWindowProcW, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, RegisterClassW,
    SetForegroundWindow, ShowWindow, UpdateLayeredWindow, ASFW_ANY, CS_HREDRAW, CS_VREDRAW,
    SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW, SW_SHOWNA, ULW_ALPHA, WM_CHAR, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KILLFOCUS, WM_SETFOCUS,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::arc_dock::{blit_premul_argb, resample_lanczos3_256, sharpen_premul};
use crate::search_engine::{CategoryCounts, SearchEngine, SearchFilter, SearchKind, SearchResult};
use crate::taskbar::get_frosted_atlas;

// ============================================================================
// IMM32 (Chinese IME) + Clipboard Paste FFI
// ============================================================================

#[repr(C)]
struct CompositionForm {
    dw_style: u32,
    pt_current_pos: POINT,
    rc_area: RECT,
}

const CFS_POINT: u32 = 0x0002;
const GCS_COMPSTR: u32 = 0x0008;
const CF_UNICODETEXT: u32 = 13;

type FnImmGetContext = unsafe extern "system" fn(HWND) -> isize;
type FnImmReleaseContext = unsafe extern "system" fn(HWND, isize) -> i32;
type FnImmSetCompositionWindow = unsafe extern "system" fn(isize, *const CompositionForm) -> i32;
type FnImmGetCompositionStringW =
    unsafe extern "system" fn(isize, u32, *mut std::ffi::c_void, u32) -> i32;

struct Imm32Api {
    get_context: FnImmGetContext,
    release_context: FnImmReleaseContext,
    set_comp_win: FnImmSetCompositionWindow,
    get_comp_str_w: FnImmGetCompositionStringW,
}

static IMM32: OnceLock<Option<Imm32Api>> = OnceLock::new();

fn imm32() -> Option<&'static Imm32Api> {
    IMM32
        .get_or_init(|| unsafe {
            let hmod = LoadLibraryW(w!("imm32.dll")).ok()?;
            let get_context: FnImmGetContext =
                std::mem::transmute(GetProcAddress(hmod, s!("ImmGetContext"))?);
            let release_context: FnImmReleaseContext =
                std::mem::transmute(GetProcAddress(hmod, s!("ImmReleaseContext"))?);
            let set_comp_win: FnImmSetCompositionWindow =
                std::mem::transmute(GetProcAddress(hmod, s!("ImmSetCompositionWindow"))?);
            let get_comp_str_w: FnImmGetCompositionStringW =
                std::mem::transmute(GetProcAddress(hmod, s!("ImmGetCompositionStringW"))?);
            Some(Imm32Api {
                get_context,
                release_context,
                set_comp_win,
                get_comp_str_w,
            })
        })
        .as_ref()
}

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(hwnd: HWND) -> i32;
    fn GetClipboardData(format: u32) -> *mut std::ffi::c_void;
    fn CloseClipboard() -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalLock(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
}

#[derive(Clone)]
enum InputEvent {
    Char(u16),
    KeyDown(u16, bool), // (vk, ctrl_held)
    ImeComp(String),
    ImeEnd,
    FocusChanged(bool),
}

static INPUT_EVENTS: Mutex<Vec<InputEvent>> = Mutex::new(Vec::new());
static IME_ANCHOR_POS: Mutex<(i32, i32)> = Mutex::new((44, 12));

// ============================================================================
// Direct2D + DirectWrite Text Renderer (matches status_bar.rs crispness)
// ============================================================================

struct SearchTextRenderer {
    _d2d: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    dwrite: IDWriteFactory,
}

impl SearchTextRenderer {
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

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        size_px: f32,
        weight: DWRITE_FONT_WEIGHT,
        color: D2D1_COLOR_F,
        align: DWRITE_TEXT_ALIGNMENT,
    ) {
        if text.is_empty() || w <= 1.0 || h <= 1.0 {
            return;
        }
        unsafe {
            let Ok(fmt): windows::core::Result<IDWriteTextFormat> = self.dwrite.CreateTextFormat(
                w!("Microsoft YaHei"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px,
                w!("zh-CN"),
            ) else {
                return;
            };
            let _ = fmt.SetTextAlignment(align);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let trim = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            if let Ok(ellipsis) = self.dwrite.CreateEllipsisTrimmingSign(&fmt) {
                let _ = fmt.SetTrimming(&trim, &ellipsis);
            }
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
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

// ============================================================================
// Scheme C: Bottom-Edge Tangent Search Bar + Upward-Growing Glass Results Card
// ============================================================================

const FILTERS: [SearchFilter; 5] = [
    SearchFilter::All,
    SearchFilter::Apps,
    SearchFilter::Files,
    SearchFilter::Settings,
    SearchFilter::Commands,
];

pub struct SearchBar {
    pub hwnd: HWND,
    engine: SearchEngine,
    text_engine: Option<SearchTextRenderer>,
    pub visible: bool,
    pub focused: bool,
    pub query: String,
    ime_comp: String,
    pub filter: SearchFilter,
    pub results: Vec<SearchResult>,
    pub counts: CategoryCounts,
    pub searching: bool,
    pub selected_idx: usize,
    hovered_idx: Option<usize>,
    pub light_theme: bool,

    // Live geometry in screen coordinates (for hit-testing & IME positioning)
    win_x: i32,
    win_y: i32,
    win_w: i32,
    win_h: i32,
    last_progress: f64,
    last_caret_blink: Instant,
    caret_visible: bool,
    needs_redraw: bool,
    surface_ready: bool,
    icon_cache: HashMap<(String, u32), Vec<u32>>,
    pending_surrogate: Option<u16>,
    pinned_open: bool,
    pending_focus: bool,
    pub should_close_dock: bool,
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    buf_w: i32,
    buf_h: i32,
}

impl Drop for SearchBar {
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

impl SearchBar {
    pub fn create() -> Self {
        unsafe {
            let class_name = w!("WinNativeShell_SearchBar");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(search_wnd_proc),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                w!("ArcSearch"),
                WS_POPUP,
                0,
                0,
                100,
                48,
                None,
                None,
                None,
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));

            Self {
                hwnd,
                engine: SearchEngine::start(),
                text_engine: SearchTextRenderer::new(),
                visible: false,
                focused: false,
                query: String::new(),
                ime_comp: String::new(),
                filter: SearchFilter::All,
                results: Vec::new(),
                counts: CategoryCounts::default(),
                searching: false,
                selected_idx: 0,
                hovered_idx: None,
                light_theme: false,
                win_x: 0,
                win_y: 0,
                win_w: 460,
                win_h: 48,
                last_progress: 0.0,
                last_caret_blink: Instant::now(),
                caret_visible: true,
                needs_redraw: false,
                surface_ready: false,
                icon_cache: HashMap::new(),
                pending_surrogate: None,
                pinned_open: false,
                pending_focus: false,
                should_close_dock: false,
                mem_dc: HDC::default(),
                hbmp: HBITMAP::default(),
                old_bmp: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                buf_w: 0,
                buf_h: 0,
            }
        }
    }

    fn dpi_scale(&self) -> f64 {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.hwnd);
            if d > 0 {
                d
            } else {
                GetDpiForSystem()
            }
        };
        if dpi > 0 {
            (dpi as f64) / 96.0
        } else {
            1.0
        }
    }

    pub fn focus_and_open(&mut self) {
        self.should_close_dock = false;
        self.visible = true;
        self.pinned_open = true;
        self.pending_focus = true;
        self.focused = true;
        self.caret_visible = true;
        self.last_caret_blink = Instant::now();
        self.needs_redraw = true;
        force_foreground_window(self.hwnd);
    }

    pub fn release_for_close(&mut self) {
        self.pinned_open = false;
        self.pending_focus = false;
        self.focused = false;
        if !self.query.is_empty() || !self.ime_comp.is_empty() {
            self.query.clear();
            self.ime_comp.clear();
            self.results.clear();
            self.surface_ready = false;
            self.needs_redraw = true;
            self.engine.set_query("", SearchFilter::All);
        }
    }

    pub fn clear_and_hide(&mut self) {
        let had_panel = !self.query.is_empty() || !self.ime_comp.is_empty();
        self.visible = false;
        self.pinned_open = false;
        self.pending_focus = false;
        self.focused = false;
        self.query.clear();
        self.ime_comp.clear();
        self.filter = SearchFilter::All;
        self.results.clear();
        self.counts = CategoryCounts::default();
        self.selected_idx = 0;
        self.hovered_idx = None;
        self.searching = false;
        self.last_progress = 0.0;
        if had_panel {
            self.surface_ready = false;
        }
        self.engine.set_query("", SearchFilter::All);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn has_ime_composition(&self) -> bool {
        !self.ime_comp.is_empty()
    }

    pub fn is_engaged(&self) -> bool {
        if !self.visible {
            return false;
        }
        if self.pinned_open || self.focused || !self.query.is_empty() || !self.ime_comp.is_empty() {
            return true;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.contains_point(pt.x, pt.y)
    }

    pub fn contains_point(&self, sx: i32, sy: i32) -> bool {
        self.visible
            && sx >= self.win_x
            && sx <= self.win_x + self.win_w
            && sy >= self.win_y
            && sy <= self.win_y + self.win_h
    }

    pub fn right_edge(&self) -> i32 {
        self.win_x + self.win_w
    }

    pub fn tick(
        &mut self,
        dock_progress: f64,
        dock_panel_radius: f64,
        dock_active: bool,
        light_theme: bool,
        fullscreen: bool,
    ) {
        if fullscreen || (!dock_active && dock_progress <= 0.02) {
            if self.visible {
                self.clear_and_hide();
            }
            return;
        }

        if self.light_theme != light_theme {
            self.light_theme = light_theme;
            self.needs_redraw = true;
        }

        // Sync focus status with OS foreground window (skip before initial post-render focus)
        if !self.pending_focus {
            let fg = unsafe { GetForegroundWindow() };
            let is_fg = fg == self.hwnd;
            if is_fg != self.focused {
                self.focused = is_fg;
                self.needs_redraw = true;
            }
        }

        // Process keyboard & IME events queued by search_wnd_proc
        self.drain_input_events();

        // Check background search engine results
        if let Some((results, counts, searching)) = self.engine.take_updates() {
            self.results = results;
            self.counts = counts;
            self.searching = searching;
            if self.selected_idx >= self.results.len() {
                self.selected_idx = 0;
            }
            self.needs_redraw = true;
        }

        // Hover tracking over results list
        if self.visible && !self.query.is_empty() {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            let new_hover = self.hit_test_result_row(pt.x, pt.y);
            if new_hover != self.hovered_idx {
                self.hovered_idx = new_hover;
                self.needs_redraw = true;
            }
        }

        // Caret blink
        if self.focused && self.last_caret_blink.elapsed().as_millis() >= 530 {
            self.caret_visible = !self.caret_visible;
            self.last_caret_blink = Instant::now();
            self.needs_redraw = true;
        }

        if !self.visible {
            self.visible = true;
            self.needs_redraw = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, if self.focused { SW_SHOW } else { SW_SHOWNA });
            }
        }

        let prog_changed = (dock_progress - self.last_progress).abs() > 0.0004;
        if self.needs_redraw || !self.surface_ready {
            self.last_progress = dock_progress;
            self.needs_redraw = false;
            self.render(dock_progress, dock_panel_radius);
        } else if prog_changed {
            self.last_progress = dock_progress;
            self.update_position_and_alpha(dock_progress, dock_panel_radius);
        }

        if self.pending_focus {
            self.pending_focus = false;
            force_foreground_window(self.hwnd);
        }
    }

    fn drain_input_events(&mut self) {
        let events: Vec<InputEvent> = {
            if let Ok(mut q) = INPUT_EVENTS.lock() {
                q.drain(..).collect()
            } else {
                Vec::new()
            }
        };

        let mut query_changed = false;
        for ev in events {
            match ev {
                InputEvent::FocusChanged(f) => {
                    self.focused = f;
                    self.caret_visible = true;
                    self.last_caret_blink = Instant::now();
                    self.needs_redraw = true;
                }
                InputEvent::ImeComp(s) => {
                    self.ime_comp = s;
                    self.needs_redraw = true;
                }
                InputEvent::ImeEnd => {
                    if !self.ime_comp.is_empty() {
                        self.ime_comp.clear();
                        self.needs_redraw = true;
                    }
                }
                InputEvent::Char(code) => {
                    // Ignore control characters (Backspace/Enter/Esc/Tab handled in KeyDown)
                    if code < 0x20 || code == 0x7F {
                        continue;
                    }
                    if (0xD800..=0xDBFF).contains(&code) {
                        self.pending_surrogate = Some(code);
                        continue;
                    }
                    if (0xDC00..=0xDFFF).contains(&code) {
                        if let Some(hi) = self.pending_surrogate.take() {
                            if let Some(ch) = std::char::decode_utf16([hi, code]).next().and_then(|r| r.ok()) {
                                self.query.push(ch);
                                query_changed = true;
                            }
                        }
                        continue;
                    }
                    self.pending_surrogate = None;
                    if let Some(ch) = char::from_u32(code as u32) {
                        self.query.push(ch);
                        query_changed = true;
                    }
                }
                InputEvent::KeyDown(vk, ctrl) => {
                    if vk == VK_BACK.0 {
                        if ctrl {
                            if !self.query.is_empty() {
                                self.query.clear();
                                query_changed = true;
                            }
                        } else if self.query.pop().is_some() {
                            query_changed = true;
                        }
                    } else if vk == VK_ESCAPE.0 {
                        self.should_close_dock = true;
                        self.clear_and_hide();
                        return;
                    } else if vk == VK_UP.0 {
                        if !self.results.is_empty() {
                            if self.selected_idx == 0 {
                                self.selected_idx = self.results.len() - 1;
                            } else {
                                self.selected_idx -= 1;
                            }
                            self.needs_redraw = true;
                        }
                    } else if vk == VK_DOWN.0 {
                        if !self.results.is_empty() {
                            self.selected_idx = (self.selected_idx + 1) % self.results.len();
                            self.needs_redraw = true;
                        }
                    } else if vk == VK_TAB.0 {
                        self.filter = self.filter.next();
                        self.selected_idx = 0;
                        query_changed = true;
                    } else if vk == VK_RETURN.0 {
                        if let Some(res) = self.results.get(self.selected_idx).cloned() {
                            SearchEngine::execute_result(&res, ctrl);
                            self.should_close_dock = true;
                            self.clear_and_hide();
                            return;
                        }
                    } else if ctrl && vk == VK_V.0 {
                        if let Some(clip) = read_clipboard_text() {
                            let clean: String = clip.chars().filter(|c| *c != '\r' && *c != '\n').collect();
                            if !clean.is_empty() {
                                self.query.push_str(&clean);
                                query_changed = true;
                            }
                        }
                    }
                }
            }
        }

        if query_changed {
            self.ime_comp.clear();
            self.selected_idx = 0;
            self.caret_visible = true;
            self.last_caret_blink = Instant::now();
            self.engine.set_query(&self.query, self.filter);
            self.needs_redraw = true;
        }
    }

    pub fn handle_left_click(&mut self, sx: i32, sy: i32) -> bool {
        if !self.contains_point(sx, sy) {
            return false;
        }
        let lx = sx - self.win_x;
        let ly = sy - self.win_y;
        let scale = self.dpi_scale();
        let input_h = (48.0 * scale).round() as i32;
        let input_top = self.win_h - input_h;

        // 1. Click in bottom input bar
        if ly >= input_top {
            // Clear (×) button on right
            if !self.query.is_empty() && lx >= self.win_w - (44.0 * scale).round() as i32 {
                self.query.clear();
                self.ime_comp.clear();
                self.engine.set_query("", self.filter);
                self.needs_redraw = true;
            }
            self.focus_and_open();
            return true;
        }

        // 2. Click on category filter tabs at top
        let filter_h = (38.0 * scale).round() as i32;
        if !self.query.is_empty() && ly < filter_h {
            let pad = (12.0 * scale).round() as i32;
            let tab_w = ((self.win_w - pad * 2) / 5).max(1);
            let idx = ((lx - pad) / tab_w).clamp(0, 4) as usize;
            if self.filter != FILTERS[idx] {
                self.filter = FILTERS[idx];
                self.selected_idx = 0;
                self.engine.set_query(&self.query, self.filter);
                self.needs_redraw = true;
            }
            self.focus_and_open();
            return true;
        }

        // 3. Click on a search result row
        if let Some(idx) = self.hit_test_result_row(sx, sy) {
            if let Some(res) = self.results.get(idx).cloned() {
                let ctrl = unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                SearchEngine::execute_result(&res, ctrl);
                self.should_close_dock = true;
                self.clear_and_hide();
                return true;
            }
        }

        self.focus_and_open();
        true
    }

    pub fn handle_right_click(&mut self, sx: i32, sy: i32) -> bool {
        if let Some(idx) = self.hit_test_result_row(sx, sy) {
            if let Some(res) = self.results.get(idx).cloned() {
                SearchEngine::execute_result(&res, true);
                self.should_close_dock = true;
                self.clear_and_hide();
                return true;
            }
        }
        false
    }

    fn hit_test_result_row(&self, sx: i32, sy: i32) -> Option<usize> {
        if !self.contains_point(sx, sy) || self.query.is_empty() || self.results.is_empty() {
            return None;
        }
        let scale = self.dpi_scale();
        let filter_h = (38.0 * scale).round() as i32;
        let row_h = (52.0 * scale).round() as i32;
        let visible_rows = self.results.len().min(8);
        let ly = sy - self.win_y;
        if ly >= filter_h && ly < filter_h + (visible_rows as i32) * row_h {
            let idx = ((ly - filter_h) / row_h) as usize;
            if idx < visible_rows {
                return Some(idx);
            }
        }
        None
    }

    fn get_row_icon(&mut self, key: &str, src_256: &[u32], size: u32) -> Vec<u32> {
        let ck = (key.to_string(), size);
        if let Some(cached) = self.icon_cache.get(&ck) {
            return cached.clone();
        }
        let mut scaled = resample_lanczos3_256(src_256, size);
        sharpen_premul(&mut scaled, size as usize, 0.22);
        if self.icon_cache.len() > 160 {
            self.icon_cache.clear();
        }
        self.icon_cache.insert(ck, scaled.clone());
        scaled
    }

    fn ensure_surface(&mut self, w: i32, h: i32) -> bool {
        if !self.mem_dc.is_invalid() && !self.bits.is_null() && self.buf_w == w && self.buf_h == h {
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
            self.buf_w = 0;
            self.buf_h = 0;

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
            self.buf_w = w;
            self.buf_h = h;
            true
        }
    }

    fn render(&mut self, dock_progress: f64, dock_panel_radius: f64) {
        let scale = self.dpi_scale();
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };

        let bar_w = (468.0 * scale).round() as i32;
        let input_h = (48.0 * scale).round() as i32;
        let filter_h = (38.0 * scale).round() as i32;
        let row_h = (52.0 * scale).round() as i32;
        let footer_h = (26.0 * scale).round() as i32;
        let bottom_margin = (12.0 * scale).round() as i32;

        let has_panel = !self.query.is_empty() || !self.ime_comp.is_empty();
        let visible_rows = self.results.len().min(8);
        let list_h = if !has_panel {
            0
        } else if visible_rows == 0 {
            (54.0 * scale).round() as i32
        } else {
            (visible_rows as i32) * row_h
        };
        let win_h = if has_panel {
            filter_h + list_h + footer_h + input_h
        } else {
            input_h
        };

        // Scheme C: Bottom-edge tangent bar right beside Arc Dock's bottom-right rim
        let target_x = (dock_panel_radius + 14.0 * scale).round() as i32;
        let max_x = (screen_w - bar_w - (16.0 * scale).round() as i32).max(16);
        let final_x = target_x.min(max_x);
        let slide_offset = ((1.0 - dock_progress.min(1.0)) * 36.0 * scale).round() as i32;
        let win_x = final_x - slide_offset;
        let win_y = (screen_h - bottom_margin - win_h).max(12);

        self.win_x = win_x;
        self.win_y = win_y;
        self.win_w = bar_w;
        self.win_h = win_h;

        // Keep IME candidate popup anchored right above the bottom input row
        if let Ok(mut pos) = IME_ANCHOR_POS.lock() {
            *pos = ((46.0 * scale).round() as i32, (win_h - input_h).max(4));
        }

        // Pre-scale icons for visible rows
        let icon_sz = (30.0 * scale).round().max(20.0) as u32;
        let mut row_icons: Vec<Option<Vec<u32>>> = Vec::with_capacity(visible_rows);
        let snap_icons: Vec<(String, Option<std::sync::Arc<Vec<u32>>>)> = self
            .results
            .iter()
            .take(visible_rows)
            .map(|r| (r.icon_path.clone(), r.pixels_256.clone()))
            .collect();
        for (key, px_opt) in snap_icons {
            if let Some(ref src) = px_opt {
                row_icons.push(Some(self.get_row_icon(&key, src, icon_sz)));
            } else {
                row_icons.push(None);
            }
        }

        let alpha_mul = 1.0f64;

        if !self.ensure_surface(bar_w, win_h) {
            return;
        }
        self.surface_ready = true;

        unsafe {
            let px = std::slice::from_raw_parts_mut(self.bits, (bar_w * win_h) as usize);
            px.fill(0);
            let radius = (16.0 * scale) as f64;

            let (bg_r, bg_g, bg_b, bg_a) = if self.light_theme {
                (248u32, 250u32, 252u32, 165u32)
            } else {
                (22u32, 24u32, 30u32, 152u32)
            };
            let (bd_r, bd_g, bd_b, bd_a) = if self.focused {
                (56u32, 189u32, 248u32, 220u32) // Luminous accent border when focused
            } else if self.light_theme {
                (255u32, 255u32, 255u32, 190u32)
            } else {
                (225u32, 238u32, 255u32, 95u32)
            };

            // 1. Apple macOS Vibrancy + 33px Gaussian Frosted Glass rounded container (zero square corners!)
            if let Some(atlas) = get_frosted_atlas() {
                atlas.draw_frosted_rounded_rect(
                    px,
                    bar_w,
                    win_h,
                    final_x,
                    win_y,
                    0,
                    0,
                    bar_w,
                    win_h,
                    radius,
                    (bd_r, bd_g, bd_b, bd_a),
                );
            } else {
                draw_rounded_rect(
                    px,
                    bar_w,
                    win_h,
                    0,
                    0,
                    bar_w,
                    win_h,
                    radius,
                    (bg_r, bg_g, bg_b, ((bg_a as f64) * alpha_mul) as u32),
                    Some((bd_r, bd_g, bd_b, ((bd_a as f64) * alpha_mul) as u32)),
                );
            }

            let input_top = win_h - input_h;

            if has_panel {
                // Hairline divider between filter bar & results, and above input bar
                let div_col = if self.light_theme {
                    (15u32, 23u32, 42u32, 26u32)
                } else {
                    (255u32, 255u32, 255u32, 26u32)
                };
                draw_hline(px, bar_w, win_h, 0, bar_w, filter_h, div_col);
                draw_hline(px, bar_w, win_h, 0, bar_w, input_top, div_col);

                // Category filter pill highlight
                let pad_x = (12.0 * scale).round() as i32;
                let tab_w = (bar_w - pad_x * 2) / 5;
                for (i, &f) in FILTERS.iter().enumerate() {
                    if f == self.filter {
                        let tx = pad_x + (i as i32) * tab_w + (2.0 * scale) as i32;
                        let ty = (6.0 * scale).round() as i32;
                        let tw = tab_w - (4.0 * scale) as i32;
                        let th = filter_h - (12.0 * scale).round() as i32;
                        let pill_col = if self.light_theme {
                            (14u32, 165u32, 233u32, 38u32)
                        } else {
                            (56u32, 189u32, 248u32, 52u32)
                        };
                        draw_rounded_rect(px, bar_w, win_h, tx, ty, tw, th, 8.0 * scale, pill_col, None);
                    }
                }

                // Result rows selection/hover highlight + icons + kind badge pills
                let row_pad_x = (8.0 * scale).round() as i32;
                for (i, item) in self.results.iter().take(visible_rows).enumerate() {
                    let ry = filter_h + (i as i32) * row_h;
                    let is_sel = i == self.selected_idx;
                    let is_hov = self.hovered_idx == Some(i);
                    if is_sel || is_hov {
                        let hl = if is_sel {
                            if self.light_theme {
                                (14u32, 165u32, 233u32, 34u32)
                            } else {
                                (56u32, 189u32, 248u32, 46u32)
                            }
                        } else if self.light_theme {
                            (15u32, 23u32, 42u32, 16u32)
                        } else {
                            (255u32, 255u32, 255u32, 18u32)
                        };
                        draw_rounded_rect(
                            px,
                            bar_w,
                            win_h,
                            row_pad_x,
                            ry + (3.0 * scale) as i32,
                            bar_w - row_pad_x * 2,
                            row_h - (6.0 * scale) as i32,
                            10.0 * scale,
                            hl,
                            None,
                        );
                    }

                    // Icon (Lanczos3 HD Shell icon or vector badge)
                    let ix = (18.0 * scale).round() as i32;
                    let iy = ry + (row_h - icon_sz as i32) / 2;
                    if let Some(Some(ref icon_px)) = row_icons.get(i) {
                        blit_premul_argb(px, bar_w, icon_px, ix, iy, icon_sz as i32);
                    } else {
                        let bc = kind_accent_color(item.kind);
                        draw_rounded_rect(
                            px,
                            bar_w,
                            win_h,
                            ix,
                            iy,
                            icon_sz as i32,
                            icon_sz as i32,
                            8.0 * scale,
                            (bc.0, bc.1, bc.2, 210),
                            None,
                        );
                    }

                    // Category badge background pill on right
                    let badge_w = (58.0 * scale).round() as i32;
                    let badge_h = (20.0 * scale).round() as i32;
                    let bx = bar_w - badge_w - (16.0 * scale).round() as i32;
                    let by = ry + (row_h - badge_h) / 2;
                    let badge_bg = if self.light_theme {
                        (15u32, 23u32, 42u32, 18u32)
                    } else {
                        (255u32, 255u32, 255u32, 22u32)
                    };
                    draw_rounded_rect(
                        px,
                        bar_w,
                        win_h,
                        bx,
                        by,
                        badge_w,
                        badge_h,
                        6.0 * scale,
                        badge_bg,
                        None,
                    );
                }
            }

            // Magnifying glass vector icon in bottom input bar
            let mg_cx = (24.0 * scale).round() as i32;
            let mg_cy = input_top + input_h / 2 - (1.0 * scale) as i32;
            let mg_col = if self.focused {
                (56u32, 189u32, 248u32, 245u32)
            } else if self.light_theme {
                (71u32, 85u32, 105u32, 220u32)
            } else {
                (148u32, 163u32, 184u32, 225u32)
            };
            draw_search_glyph(px, bar_w, win_h, mg_cx, mg_cy, scale, mg_col);

            let _ = GdiFlush();

            // 2. Direct2D + DirectWrite crisp text rendering pass
            if let Some(ref te) = self.text_engine {
                let bind_rect = RECT {
                    left: 0,
                    top: 0,
                    right: bar_w,
                    bottom: win_h,
                };
                if te.target.BindDC(self.mem_dc, &bind_rect).is_ok() {
                    te.target.BeginDraw();

                    let fg_col = if self.light_theme {
                        D2D1_COLOR_F { r: 0.06, g: 0.09, b: 0.16, a: 1.0 }
                    } else {
                        D2D1_COLOR_F { r: 0.97, g: 0.98, b: 1.0, a: 1.0 }
                    };
                    let muted_col = if self.light_theme {
                        D2D1_COLOR_F { r: 0.39, g: 0.45, b: 0.55, a: 1.0 }
                    } else {
                        D2D1_COLOR_F { r: 0.58, g: 0.64, b: 0.72, a: 1.0 }
                    };
                    let accent_col = D2D1_COLOR_F { r: 0.22, g: 0.74, b: 0.97, a: 1.0 };

                    if has_panel {
                        // Filter tabs
                        let pad_x = (12.0 * scale) as f32;
                        let tab_w = ((bar_w as f32) - pad_x * 2.0) / 5.0;
                        for (i, &f) in FILTERS.iter().enumerate() {
                            let count = match f {
                                SearchFilter::All => self.counts.all,
                                SearchFilter::Apps => self.counts.apps,
                                SearchFilter::Files => self.counts.files,
                                SearchFilter::Settings => self.counts.settings,
                                SearchFilter::Commands => self.counts.commands,
                            };
                            let label = if count > 0 {
                                format!("{} {}", f.label(), count)
                            } else {
                                f.label().to_string()
                            };
                            let col = if f == self.filter { accent_col } else { muted_col };
                            let wgt = if f == self.filter {
                                DWRITE_FONT_WEIGHT_SEMI_BOLD
                            } else {
                                DWRITE_FONT_WEIGHT_NORMAL
                            };
                            te.draw_text(
                                &label,
                                pad_x + (i as f32) * tab_w,
                                0.0,
                                tab_w,
                                filter_h as f32,
                                (12.0 * scale) as f32,
                                wgt,
                                col,
                                DWRITE_TEXT_ALIGNMENT_CENTER,
                            );
                        }

                        // Result rows text
                        if visible_rows == 0 {
                            let msg = if self.searching {
                                "正在检索 Windows 索引与应用…"
                            } else {
                                "未找到匹配的应用、文件或设置"
                            };
                            te.draw_text(
                                msg,
                                0.0,
                                filter_h as f32,
                                bar_w as f32,
                                list_h as f32,
                                (12.5 * scale) as f32,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                muted_col,
                                DWRITE_TEXT_ALIGNMENT_CENTER,
                            );
                        } else {
                            let text_x = (58.0 * scale) as f32;
                            let badge_w = (58.0 * scale) as f32;
                            let text_w = (bar_w as f32) - text_x - badge_w - (26.0 * scale) as f32;

                            for (i, item) in self.results.iter().take(visible_rows).enumerate() {
                                let ry = (filter_h + (i as i32) * row_h) as f32;
                                // Fallback icon letter when no Shell icon
                                if row_icons.get(i).and_then(|o| o.as_ref()).is_none() {
                                    let sym = match item.kind {
                                        SearchKind::Calculator => "=",
                                        SearchKind::Setting | SearchKind::ControlPanel => "⚙",
                                        SearchKind::Command => "↗",
                                        _ => "✦",
                                    };
                                    te.draw_text(
                                        sym,
                                        (18.0 * scale) as f32,
                                        ry + ((row_h - icon_sz as i32) / 2) as f32,
                                        icon_sz as f32,
                                        icon_sz as f32,
                                        (14.0 * scale) as f32,
                                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                        D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
                                        DWRITE_TEXT_ALIGNMENT_CENTER,
                                    );
                                }

                                // Primary title
                                te.draw_text(
                                    &item.title,
                                    text_x,
                                    ry + (6.0 * scale) as f32,
                                    text_w,
                                    (22.0 * scale) as f32,
                                    (13.5 * scale) as f32,
                                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                    fg_col,
                                    DWRITE_TEXT_ALIGNMENT_LEADING,
                                );
                                // Subtitle / full path
                                te.draw_text(
                                    &item.subtitle,
                                    text_x,
                                    ry + (28.0 * scale) as f32,
                                    text_w,
                                    (18.0 * scale) as f32,
                                    (11.0 * scale) as f32,
                                    DWRITE_FONT_WEIGHT_NORMAL,
                                    muted_col,
                                    DWRITE_TEXT_ALIGNMENT_LEADING,
                                );
                                // Category badge text
                                te.draw_text(
                                    item.kind.badge(),
                                    (bar_w as f32) - badge_w - (16.0 * scale) as f32,
                                    ry,
                                    badge_w,
                                    row_h as f32,
                                    (10.5 * scale) as f32,
                                    DWRITE_FONT_WEIGHT_MEDIUM,
                                    muted_col,
                                    DWRITE_TEXT_ALIGNMENT_CENTER,
                                );
                            }
                        }

                        // Footer hint
                        let footer_y = (filter_h + list_h) as f32;
                        let hint = if self.searching {
                            "正在同步 Windows 全盘索引… · ↑↓ 选择 · Enter 打开 · Tab 切换分类"
                        } else {
                            "↑↓ 选择 · Enter 打开 · Ctrl+Enter / 右键定位文件 · Tab 切换分类"
                        };
                        te.draw_text(
                            hint,
                            (16.0 * scale) as f32,
                            footer_y,
                            (bar_w as f32) - (32.0 * scale) as f32,
                            footer_h as f32,
                            (10.5 * scale) as f32,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            muted_col,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                    }

                    // Bottom input field text (query + live IME composition + blinking caret)
                    let in_x = (44.0 * scale) as f32;
                    let in_w = (bar_w as f32) - in_x - (44.0 * scale) as f32;
                    if self.query.is_empty() && self.ime_comp.is_empty() {
                        let placeholder = if self.focused {
                            "搜索应用、文档、文件、系统设置或输入算式…"
                        } else {
                            "点击或按 Win 键搜索整个电脑…"
                        };
                        te.draw_text(
                            placeholder,
                            in_x,
                            input_top as f32,
                            in_w,
                            input_h as f32,
                            (13.5 * scale) as f32,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            muted_col,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                    } else {
                        let mut display = self.query.clone();
                        if !self.ime_comp.is_empty() {
                            display.push_str(&format!("[{}]", self.ime_comp));
                        }
                        if self.focused && self.caret_visible {
                            display.push('|');
                        }
                        te.draw_text(
                            &display,
                            in_x,
                            input_top as f32,
                            in_w,
                            input_h as f32,
                            (14.0 * scale) as f32,
                            DWRITE_FONT_WEIGHT_MEDIUM,
                            fg_col,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );

                        // Clear (×) button
                        te.draw_text(
                            "×",
                            (bar_w as f32) - (40.0 * scale) as f32,
                            input_top as f32,
                            (32.0 * scale) as f32,
                            input_h as f32,
                            (17.0 * scale) as f32,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            muted_col,
                            DWRITE_TEXT_ALIGNMENT_CENTER,
                        );
                    }

                    let _ = te.target.EndDraw(None, None);
                }
            }

            let pt_dst = POINT { x: win_x, y: win_y };
            let sz = SIZE { cx: bar_w, cy: win_h };
            let pt_src = POINT { x: 0, y: 0 };
            let global_alpha = (dock_progress.clamp(0.0, 1.0) * 255.0).round() as u8;
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: global_alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let screen_dc = GetDC(None);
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

    /// Hardware-composited position + fade update during ArcDock slide-in/out (zero pixel redraw).
    fn update_position_and_alpha(&mut self, dock_progress: f64, dock_panel_radius: f64) {
        if !self.surface_ready || self.mem_dc.is_invalid() || self.buf_w <= 0 || self.buf_h <= 0 {
            return;
        }
        let scale = self.dpi_scale();
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let bar_w = self.buf_w;
        let win_h = self.buf_h;
        let target_x = (dock_panel_radius + 14.0 * scale).round() as i32;
        let max_x = (screen_w - bar_w - (16.0 * scale).round() as i32).max(16);
        let final_x = target_x.min(max_x);
        let slide_offset = ((1.0 - dock_progress.min(1.0)) * 36.0 * scale).round() as i32;
        self.win_x = final_x - slide_offset;

        let pt_dst = POINT {
            x: self.win_x,
            y: self.win_y,
        };
        let global_alpha = (dock_progress.clamp(0.0, 1.0) * 255.0).round() as u8;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: global_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            // Pass None for hdcSrc/psize/pptSrc so DWM updates transform & opacity in GPU with ZERO pixel upload!
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pt_dst),
                None,
                None,
                None,
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

fn force_foreground_window(hwnd: HWND) {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.is_invalid() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn kind_accent_color(kind: SearchKind) -> (u32, u32, u32) {
    match kind {
        SearchKind::App => (56, 189, 248),
        SearchKind::Setting | SearchKind::ControlPanel => (99, 102, 241),
        SearchKind::Document => (239, 68, 68),
        SearchKind::Folder => (245, 158, 11),
        SearchKind::Media => (168, 85, 247),
        SearchKind::File => (100, 116, 139),
        SearchKind::Calculator => (34, 197, 94),
        SearchKind::Command => (14, 165, 233),
    }
}

// ============================================================================
// Anti-Aliased ARGB Pixel Primitives
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    radius: f64,
    fill: (u32, u32, u32, u32),
    border: Option<(u32, u32, u32, u32)>,
) {
    let r = radius.min((w as f64) / 2.0).min((h as f64) / 2.0);
    let x1 = (x0 + w).min(buf_w);
    let y1 = (y0 + h).min(buf_h);
    let sx0 = x0.max(0);
    let sy0 = y0.max(0);

    let cx_min = (x0 as f64) + r;
    let cx_max = (x0 + w) as f64 - r;
    let cy_min = (y0 as f64) + r;
    let cy_max = (y0 + h) as f64 - r;

    for y in sy0..y1 {
        let fy = y as f64 + 0.5;
        let dy = if fy < cy_min {
            cy_min - fy
        } else if fy > cy_max {
            fy - cy_max
        } else {
            0.0
        };
        let row = (y * buf_w) as usize;
        for x in sx0..x1 {
            let fx = x as f64 + 0.5;
            let dx = if fx < cx_min {
                cx_min - fx
            } else if fx > cx_max {
                fx - cx_max
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt() - r;
            if dist > 0.75 {
                continue;
            }
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let is_border = border.is_some() && dist > -1.35;
            let (cr, cg, cb, ca) = if is_border {
                let b = border.unwrap();
                (b.0, b.1, b.2, ((b.3 as f64) * cov) as u32)
            } else {
                (fill.0, fill.1, fill.2, ((fill.3 as f64) * cov) as u32)
            };
            blend_pixel(px, row + x as usize, cr, cg, cb, ca);
        }
    }
}

fn draw_hline(px: &mut [u32], buf_w: i32, buf_h: i32, x0: i32, x1: i32, y: i32, col: (u32, u32, u32, u32)) {
    if y < 0 || y >= buf_h {
        return;
    }
    let row = (y * buf_w) as usize;
    for x in x0.max(0)..x1.min(buf_w) {
        blend_pixel(px, row + x as usize, col.0, col.1, col.2, col.3);
    }
}

fn draw_search_glyph(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    cx: i32,
    cy: i32,
    scale: f64,
    col: (u32, u32, u32, u32),
) {
    let r = 6.2 * scale;
    let thick = 1.65 * scale;
    let bound = (12.0 * scale).ceil() as i32;
    for dy in -bound..=bound {
        let y = cy + dy;
        if y < 0 || y >= buf_h {
            continue;
        }
        for dx in -bound..=bound {
            let x = cx + dx;
            if x < 0 || x >= buf_w {
                continue;
            }
            let fx = dx as f64;
            let fy = dy as f64;
            // Ring
            let d_ring = ((fx * fx + fy * fy).sqrt() - r).abs();
            // Handle segment from (4.5, 4.5) to (9.0, 9.0) * scale
            let ax = 4.4 * scale;
            let ay = 4.4 * scale;
            let bx = 9.2 * scale;
            let by = 9.2 * scale;
            let vx = bx - ax;
            let vy = by - ay;
            let t = (((fx - ax) * vx + (fy - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            let px_h = ax + t * vx;
            let py_h = ay + t * vy;
            let d_handle = ((fx - px_h).powi(2) + (fy - py_h).powi(2)).sqrt();

            let d = d_ring.min(d_handle);
            if d <= thick * 0.5 + 0.8 {
                let cov = (thick * 0.5 + 0.5 - d).clamp(0.0, 1.0);
                let sa = ((col.3 as f64) * cov) as u32;
                blend_pixel(px, (y * buf_w + x) as usize, col.0, col.1, col.2, sa);
            }
        }
    }
}

#[inline]
fn blend_pixel(px: &mut [u32], idx: usize, sr: u32, sg: u32, sb: u32, sa: u32) {
    if sa == 0 {
        return;
    }
    let pr = (sr * sa + 127) / 255;
    let pg = (sg * sa + 127) / 255;
    let pb = (sb * sa + 127) / 255;
    let d = px[idx];
    let da = (d >> 24) & 0xFF;
    if da == 0 || sa == 255 {
        px[idx] = (sa << 24) | (pr << 16) | (pg << 8) | pb;
        return;
    }
    let inv = 255 - sa;
    let dr = (d >> 16) & 0xFF;
    let dg = (d >> 8) & 0xFF;
    let db = d & 0xFF;
    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (pr + (dr * inv + 127) / 255).min(oa);
    let og = (pg + (dg * inv + 127) / 255).min(oa);
    let ob = (pb + (db * inv + 127) / 255).min(oa);
    px[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
}

fn read_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(HWND::default()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let res = if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 512 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let s = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(handle);
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        let _ = CloseClipboard();
        res
    }
}

// ============================================================================
// Window Procedure (Native Keyboard + Full Chinese IME Support)
// ============================================================================

unsafe extern "system" fn search_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SETFOCUS => {
            if let Ok(mut q) = INPUT_EVENTS.lock() {
                q.push(InputEvent::FocusChanged(true));
            }
        }
        WM_KILLFOCUS => {
            if let Ok(mut q) = INPUT_EVENTS.lock() {
                q.push(InputEvent::FocusChanged(false));
            }
        }
        WM_CHAR => {
            let code = (wparam.0 & 0xFFFF) as u16;
            if let Ok(mut q) = INPUT_EVENTS.lock() {
                q.push(InputEvent::Char(code));
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if matches!(
                vk,
                x if x == VK_BACK.0
                    || x == VK_ESCAPE.0
                    || x == VK_RETURN.0
                    || x == VK_UP.0
                    || x == VK_DOWN.0
                    || x == VK_TAB.0
                    || (ctrl && x == VK_V.0)
            ) {
                if let Ok(mut q) = INPUT_EVENTS.lock() {
                    q.push(InputEvent::KeyDown(vk, ctrl));
                }
                return LRESULT(0);
            }
        }
        WM_IME_STARTCOMPOSITION => {
            if let Some(api) = imm32() {
                let himc = (api.get_context)(hwnd);
                if himc != 0 {
                    let (ax, ay) = IME_ANCHOR_POS.lock().map(|g| *g).unwrap_or((44, 12));
                    let cf = CompositionForm {
                        dw_style: CFS_POINT,
                        pt_current_pos: POINT { x: ax, y: ay },
                        rc_area: RECT::default(),
                    };
                    let _ = (api.set_comp_win)(himc, &cf);
                    let _ = (api.release_context)(hwnd, himc);
                }
            }
        }
        WM_IME_COMPOSITION => {
            if (lparam.0 as u32 & GCS_COMPSTR) != 0 {
                if let Some(api) = imm32() {
                    let himc = (api.get_context)(hwnd);
                    if himc != 0 {
                        let bytes =
                            (api.get_comp_str_w)(himc, GCS_COMPSTR, std::ptr::null_mut(), 0);
                        if bytes > 0 {
                            let u16_len = (bytes as usize) / 2;
                            let mut buf = vec![0u16; u16_len];
                            let got = (api.get_comp_str_w)(
                                himc,
                                GCS_COMPSTR,
                                buf.as_mut_ptr() as *mut _,
                                bytes as u32,
                            );
                            if got > 0 {
                                let s = String::from_utf16_lossy(&buf[..(got as usize / 2)]);
                                if let Ok(mut q) = INPUT_EVENTS.lock() {
                                    q.push(InputEvent::ImeComp(s));
                                }
                            }
                        } else if let Ok(mut q) = INPUT_EVENTS.lock() {
                            q.push(InputEvent::ImeComp(String::new()));
                        }
                        let _ = (api.release_context)(hwnd, himc);
                    }
                }
            }
        }
        WM_IME_ENDCOMPOSITION => {
            if let Ok(mut q) = INPUT_EVENTS.lock() {
                q.push(InputEvent::ImeEnd);
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
