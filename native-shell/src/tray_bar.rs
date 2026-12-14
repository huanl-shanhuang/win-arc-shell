use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{s, w, Interface, BSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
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
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_BINARY, REG_DWORD, REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess,
    QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationElement3,
    IUIAutomationInvokePattern, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_InvokePatternId,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_D, VK_LWIN, VK_N, VK_SPACE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, BringWindowToTop, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, EnumChildWindows, EnumWindows, FindWindowW, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW,
    RegisterClassW, SendMessageTimeoutW, SetForegroundWindow, SetWindowPos, ShowWindow,
    TrackPopupMenuEx, UpdateLayeredWindow, ASFW_ANY, CS_HREDRAW, CS_VREDRAW, GWL_EXSTYLE,
    GWL_STYLE, HWND_TOPMOST, MF_SEPARATOR, MF_STRING, SM_CXSCREEN, SM_CYSCREEN, SMTO_ABORTIFHUNG,
    SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA, SW_SHOWNORMAL,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, ULW_ALPHA, WM_INPUTLANGCHANGEREQUEST,
    WM_MOUSEWHEEL, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::arc_dock::{blit_premul_argb, sharpen_premul};
use crate::system_controls::{
    get_battery_info, open_settings_uri, AudioController, BatteryInfo, BrightnessController,
};
use crate::taskbar::{
    enumerate_running_apps, expand_stalled_maximized_windows, get_cached_256_icon,
    get_frosted_atlas, show_desktop_native,
};

const WM_IME_CONTROL_MSG: u32 = 0x0283;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_SETCONVERSIONMODE: usize = 0x0002;
const IMC_GETOPENSTATUS: usize = 0x0005;
const IMC_SETOPENSTATUS: usize = 0x0006;

static WHEEL_DELTA_ACCUM: Mutex<i32> = Mutex::new(0);

static LAST_CUSTOM_POPUP_MENU: AtomicIsize = AtomicIsize::new(0);

/// Returns true while a native Windows `#32768` popup menu (or a custom tray app context menu)
/// is currently visible on screen, so the shell keeps the taskbar open for the user to pick an item.
pub fn is_native_popup_menu_open() -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("#32768"), None) {
            if !hwnd.is_invalid() && IsWindowVisible(hwnd).as_bool() {
                return true;
            }
        }
        let custom_raw = LAST_CUSTOM_POPUP_MENU.load(Ordering::Relaxed);
        if custom_raw != 0 {
            let h = HWND(custom_raw as *mut std::ffi::c_void);
            if !h.is_invalid() && IsWindowVisible(h).as_bool() {
                return true;
            }
            LAST_CUSTOM_POPUP_MENU.store(0, Ordering::Relaxed);
        }
    }
    false
}

// ============================================================================
// IMM32 Default IME Window FFI (Real-time Chinese / English IME mode sync)
// ============================================================================

type FnImmGetDefaultIMEWnd = unsafe extern "system" fn(HWND) -> HWND;

fn imm_get_default_ime_wnd(hwnd: HWND) -> HWND {
    static FN_PTR: OnceLock<Option<FnImmGetDefaultIMEWnd>> = OnceLock::new();
    let f = FN_PTR.get_or_init(|| unsafe {
        let hmod = LoadLibraryW(w!("imm32.dll")).ok()?;
        let proc = GetProcAddress(hmod, s!("ImmGetDefaultIMEWnd"))?;
        Some(std::mem::transmute(proc))
    });
    if let Some(func) = f {
        unsafe { func(hwnd) }
    } else {
        HWND::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImeMode {
    Chinese,
    English,
}

fn query_foreground_ime_mode(own_hwnd: HWND) -> (ImeMode, HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == own_hwnd {
            return (ImeMode::Chinese, HWND::default());
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let hkl = GetKeyboardLayout(tid);
        let lang_id = (hkl.0 as usize) & 0xFFFF;
        if lang_id != 0x0804 && lang_id != 0x0404 && lang_id != 0x0C04 && lang_id != 0x1004 {
            return (ImeMode::English, fg);
        }
        let ime_wnd = imm_get_default_ime_wnd(fg);
        if ime_wnd.is_invalid() {
            return (ImeMode::Chinese, fg);
        }
        let mut open_status: usize = 1;
        let ok_open = SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL_MSG,
            WPARAM(IMC_GETOPENSTATUS),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            25,
            Some(&mut open_status),
        )
        .0 != 0;
        let mut conv_mode: usize = 1;
        let ok_conv = SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL_MSG,
            WPARAM(IMC_GETCONVERSIONMODE),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            25,
            Some(&mut conv_mode),
        )
        .0 != 0;

        if ok_open && open_status == 0 {
            return (ImeMode::English, fg);
        }
        if ok_conv && (conv_mode & 0x0001) == 0 {
            return (ImeMode::English, fg);
        }
        (ImeMode::Chinese, fg)
    }
}

fn toggle_foreground_ime_mode(last_fg: HWND, current_mode: ImeMode) -> ImeMode {
    unsafe {
        let fg = {
            let cur = GetForegroundWindow();
            if !cur.is_invalid() {
                cur
            } else {
                last_fg
            }
        };
        if fg.is_invalid() {
            return current_mode;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let hkl = GetKeyboardLayout(tid);
        let lang_id = (hkl.0 as usize) & 0xFFFF;
        if lang_id != 0x0804 && lang_id != 0x0404 && lang_id != 0x0C04 && lang_id != 0x1004 {
            let _ = PostMessageW(fg, WM_INPUTLANGCHANGEREQUEST, WPARAM(0x0002), LPARAM(0));
            return ImeMode::Chinese;
        }
        let ime_wnd = imm_get_default_ime_wnd(fg);
        if !ime_wnd.is_invalid() {
            let mut conv_mode: usize = 0;
            let _ = SendMessageTimeoutW(
                ime_wnd,
                WM_IME_CONTROL_MSG,
                WPARAM(IMC_GETCONVERSIONMODE),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                35,
                Some(&mut conv_mode),
            );
            let target_chinese = current_mode == ImeMode::English;
            let mut dummy: usize = 0;
            if target_chinese {
                let _ = SendMessageTimeoutW(
                    ime_wnd,
                    WM_IME_CONTROL_MSG,
                    WPARAM(IMC_SETOPENSTATUS),
                    LPARAM(1),
                    SMTO_ABORTIFHUNG,
                    35,
                    Some(&mut dummy),
                );
                let new_conv = conv_mode | 0x0001;
                let _ = SendMessageTimeoutW(
                    ime_wnd,
                    WM_IME_CONTROL_MSG,
                    WPARAM(IMC_SETCONVERSIONMODE),
                    LPARAM(new_conv as isize),
                    SMTO_ABORTIFHUNG,
                    35,
                    Some(&mut dummy),
                );
                return ImeMode::Chinese;
            } else {
                let new_conv = conv_mode & !0x0001;
                let _ = SendMessageTimeoutW(
                    ime_wnd,
                    WM_IME_CONTROL_MSG,
                    WPARAM(IMC_SETCONVERSIONMODE),
                    LPARAM(new_conv as isize),
                    SMTO_ABORTIFHUNG,
                    35,
                    Some(&mut dummy),
                );
                return ImeMode::English;
            }
        }
        current_mode
    }
}

fn send_win_shortcut(vk: VIRTUAL_KEY) {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_LWIN,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_LWIN,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

// ============================================================================
// Direct2D + DirectWrite Text Renderer
// ============================================================================

struct TrayTextRenderer {
    _d2d: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    dwrite: IDWriteFactory,
}

impl TrayTextRenderer {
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
// WIC In-Memory PNG Decoder + Lanczos3 Arbitrary-Size Resampler
// ============================================================================

#[derive(Clone)]
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u32>>,
    pub is_mono_white: bool,
}

fn check_mono_white(pixels: &[u32]) -> bool {
    let mut non_zero = 0u64;
    let mut sum_lum = 0u64;
    let mut sum_sat = 0u64;
    for &p in pixels {
        let a = (p >> 24) & 0xFF;
        if a < 24 {
            continue;
        }
        // Unpremultiply approximately for saturation check
        let r = (((p >> 16) & 0xFF) * 255 / a).min(255);
        let g = (((p >> 8) & 0xFF) * 255 / a).min(255);
        let b = ((p & 0xFF) * 255 / a).min(255);
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        sum_lum += (r + g + b) as u64 / 3;
        sum_sat += (max_c - min_c) as u64;
        non_zero += 1;
    }
    if non_zero == 0 {
        return false;
    }
    (sum_lum / non_zero) >= 210 && (sum_sat / non_zero) <= 26
}

fn decode_png_with_wic(wic: &IWICImagingFactory, bytes: &[u8]) -> Option<IconImage> {
    if bytes.len() < 16 {
        return None;
    }
    unsafe {
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            return None;
        }
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = w * 4;
        let mut pixels = vec![0u32; (w * h) as usize];
        let byte_slice = std::slice::from_raw_parts_mut(pixels.as_mut_ptr() as *mut u8, (stride * h) as usize);
        converter.CopyPixels(std::ptr::null(), stride, byte_slice).ok()?;
        let is_mono_white = check_mono_white(&pixels);
        Some(IconImage {
            width: w,
            height: h,
            pixels: Arc::new(pixels),
            is_mono_white,
        })
    }
}

fn lanczos3_weight(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-8 {
        1.0
    } else if ax < 3.0 {
        let px = std::f64::consts::PI * ax;
        let px3 = px / 3.0;
        (px.sin() / px) * (px3.sin() / px3)
    } else {
        0.0
    }
}

fn resample_lanczos3_any(src: &[u32], sw: u32, sh: u32, dst_size: u32) -> Vec<u32> {
    if sw == dst_size && sh == dst_size {
        return src.to_vec();
    }
    let dw = dst_size as usize;
    let dh = dst_size as usize;
    let sw_i = sw as i32;
    let sh_i = sh as i32;
    let scale_x = (sw as f64) / (dst_size as f64);
    let scale_y = (sh as f64) / (dst_size as f64);
    let sup_x = if scale_x > 1.0 { 3.0 * scale_x } else { 3.0 };
    let sup_y = if scale_y > 1.0 { 3.0 * scale_y } else { 3.0 };
    let inv_fx = if scale_x > 1.0 { 1.0 / scale_x } else { 1.0 };
    let inv_fy = if scale_y > 1.0 { 1.0 / scale_y } else { 1.0 };

    // Horizontal pass -> temp f64 buffer (premul A, R, G, B)
    let mut temp = vec![[0.0f64; 4]; dw * (sh as usize)];
    for sy in 0..(sh as usize) {
        let srow = sy * (sw as usize);
        let trow = sy * dw;
        for dx in 0..dw {
            let sx_center = (dx as f64 + 0.5) * scale_x - 0.5;
            let x0 = (sx_center - sup_x).floor() as i32;
            let x1 = (sx_center + sup_x).ceil() as i32;
            let mut acc = [0.0f64; 4];
            let mut wsum = 0.0f64;
            for sx in x0..=x1 {
                let w = lanczos3_weight((sx as f64 - sx_center) * inv_fx);
                if w == 0.0 {
                    continue;
                }
                let cx = sx.clamp(0, sw_i - 1) as usize;
                let p = src[srow + cx];
                acc[0] += (((p >> 24) & 0xFF) as f64) * w;
                acc[1] += (((p >> 16) & 0xFF) as f64) * w;
                acc[2] += (((p >> 8) & 0xFF) as f64) * w;
                acc[3] += ((p & 0xFF) as f64) * w;
                wsum += w;
            }
            if wsum.abs() > 1e-9 {
                let inv = 1.0 / wsum;
                temp[trow + dx] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
            }
        }
    }

    // Vertical pass -> output premultiplied ARGB
    let mut out = vec![0u32; dw * dh];
    for dy in 0..dh {
        let sy_center = (dy as f64 + 0.5) * scale_y - 0.5;
        let y0 = (sy_center - sup_y).floor() as i32;
        let y1 = (sy_center + sup_y).ceil() as i32;
        let orow = dy * dw;
        for dx in 0..dw {
            let mut acc = [0.0f64; 4];
            let mut wsum = 0.0f64;
            for sy in y0..=y1 {
                let w = lanczos3_weight((sy as f64 - sy_center) * inv_fy);
                if w == 0.0 {
                    continue;
                }
                let cy = sy.clamp(0, sh_i - 1) as usize;
                let t = temp[cy * dw + dx];
                acc[0] += t[0] * w;
                acc[1] += t[1] * w;
                acc[2] += t[2] * w;
                acc[3] += t[3] * w;
                wsum += w;
            }
            if wsum.abs() > 1e-9 {
                let inv = 1.0 / wsum;
                let a = (acc[0] * inv).round().clamp(0.0, 255.0) as u32;
                let r = (acc[1] * inv).round().clamp(0.0, a as f64) as u32;
                let g = (acc[2] * inv).round().clamp(0.0, a as f64) as u32;
                let b = (acc[3] * inv).round().clamp(0.0, a as f64) as u32;
                out[orow + dx] = (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
    }
    out
}

fn tint_dark_slate(pixels: &mut [u32]) {
    for p in pixels.iter_mut() {
        let a = (*p >> 24) & 0xFF;
        if a == 0 {
            continue;
        }
        let r = (30 * a + 127) / 255;
        let g = (41 * a + 127) / 255;
        let b = (59 * a + 127) / 255;
        *p = (a << 24) | (r << 16) | (g << 8) | b;
    }
}

// ============================================================================
// Asynchronous Native UIA System Tray Worker (Exact Windows 11 Mirror)
// ============================================================================

#[derive(Clone)]
pub struct TrayApp {
    pub uia_name: String,
    pub display_name: String,
    pub exe_path: String,
    pub reg_key: String,
    pub pids: Vec<u32>,
    pub is_usb: bool,
    pub promoted: bool,
    pub icon: Option<IconImage>,
}

#[derive(Clone, Default)]
struct TraySnapshot {
    pinned_usb: Option<TrayApp>,
    hidden_apps: Vec<TrayApp>,
    generation: u64,
}

enum TrayCmd {
    RefreshNow,
    InvokeItem {
        app: TrayApp,
        anchor_x: i32,
        anchor_y: i32,
        is_right_click: bool,
    },
    SetPromoted {
        reg_key: String,
        promoted: bool,
    },
}

fn is_usb_tray_name(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("安全删除硬件")
        || low.contains("弹出媒体")
        || low.contains("safely remove")
        || low.contains("eject media")
}

fn find_content_bridge(parent_cls: PCWSTR) -> HWND {
    unsafe {
        let Ok(parent) = FindWindowW(parent_cls, None) else {
            return HWND::default();
        };
        if parent.is_invalid() {
            return HWND::default();
        }
        let mut found = HWND::default();
        unsafe extern "system" fn enum_child(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let out = &mut *(lparam.0 as *mut HWND);
            let mut cls = [0u16; 96];
            let len = GetClassNameW(hwnd, &mut cls);
            if len > 0 {
                let s = String::from_utf16_lossy(&cls[..len as usize]);
                if s == "Windows.UI.Composition.DesktopWindowContentBridge" {
                    *out = hwnd;
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        let _ = EnumChildWindows(
            parent,
            Some(enum_child),
            LPARAM(&mut found as *mut HWND as isize),
        );
        found
    }
}

fn collect_bridge_notify_elements(
    uia: &IUIAutomation,
) -> Vec<(String, bool, IUIAutomationElement)> {
    let mut out = Vec::new();
    unsafe {
        let cond = match uia.CreatePropertyCondition(
            UIA_AutomationIdPropertyId,
            &VARIANT::from(BSTR::from("NotifyItemIcon")),
        ) {
            Ok(c) => c,
            Err(_) => return out,
        };

        for (cls, promoted) in [
            (w!("Shell_TrayWnd"), true),
            (w!("TopLevelWindowForOverflowXamlIsland"), false),
        ] {
            let bridge = find_content_bridge(cls);
            if bridge.is_invalid() {
                continue;
            }
            let Ok(root) = uia.ElementFromHandle(bridge) else {
                continue;
            };
            let Ok(arr) = root.FindAll(TreeScope_Descendants, &cond) else {
                continue;
            };
            let len = arr.Length().unwrap_or(0);
            for i in 0..len {
                if let Ok(el) = arr.GetElement(i) {
                    if let Ok(bname) = el.CurrentName() {
                        let name = bname.to_string();
                        if !name.trim().is_empty() {
                            out.push((name, promoted, el));
                        }
                    }
                }
            }
        }
    }
    out
}

fn resolve_known_folder_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let mappings = [
        (
            "{6D809377-6AF0-444B-8957-A3773F02200E}",
            std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string()),
        ),
        (
            "{905E63B6-C1BF-494E-B29C-65B732D3D21A}",
            std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string()),
        ),
        (
            "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}",
            std::env::var("ProgramFiles(x86)")
                .unwrap_or_else(|_| r"C:\Program Files (x86)".to_string()),
        ),
        (
            "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}",
            r"C:\Windows\System32".to_string(),
        ),
        (
            "{F38BF404-1D43-42F2-9305-67DE0B28FC23}",
            r"C:\Windows".to_string(),
        ),
    ];
    for (guid, prefix) in &mappings {
        let lower_raw = trimmed.to_ascii_lowercase();
        let lower_guid = guid.to_ascii_lowercase();
        if lower_raw.starts_with(&lower_guid) {
            return format!("{prefix}{}", &trimmed[guid.len()..]);
        }
    }
    trimmed.to_string()
}

fn collect_running_process_map() -> HashMap<String, Vec<u32>> {
    let mut map: HashMap<String, Vec<u32>> = HashMap::new();
    let mut pids = vec![0u32; 2048];
    let mut bytes_returned: u32 = 0;
    unsafe {
        if EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut bytes_returned,
        )
        .is_err()
        {
            return map;
        }
        let count = (bytes_returned as usize) / std::mem::size_of::<u32>();
        let mut buf = [0u16; 1024];
        for &pid in &pids[..count] {
            if pid == 0 {
                continue;
            }
            let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                hproc,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(hproc);
            if ok && len > 0 {
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                map.entry(path.to_ascii_lowercase()).or_default().push(pid);
            }
        }
    }
    map
}

fn read_reg_string(hkey: HKEY, name: PCWSTR) -> Option<String> {
    unsafe {
        let mut reg_type = windows::Win32::System::Registry::REG_VALUE_TYPE(0);
        let mut size: u32 = 0;
        if RegQueryValueExW(hkey, name, None, Some(&mut reg_type), None, Some(&mut size)).is_err()
            || size == 0
            || reg_type != REG_SZ
        {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        if RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

fn read_reg_dword(hkey: HKEY, name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut reg_type = windows::Win32::System::Registry::REG_VALUE_TYPE(0);
        let mut val: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        if RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut reg_type),
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut size),
        )
        .is_ok()
            && reg_type == REG_DWORD
        {
            Some(val)
        } else {
            None
        }
    }
}

fn read_reg_binary(hkey: HKEY, name: PCWSTR) -> Option<Vec<u8>> {
    unsafe {
        let mut reg_type = windows::Win32::System::Registry::REG_VALUE_TYPE(0);
        let mut size: u32 = 0;
        if RegQueryValueExW(hkey, name, None, Some(&mut reg_type), None, Some(&mut size)).is_err()
            || size == 0
            || size > 2_000_000
            || reg_type != REG_BINARY
        {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
        .is_ok()
        {
            buf.truncate(size as usize);
            Some(buf)
        } else {
            None
        }
    }
}

fn set_notify_icon_promoted(reg_key: &str, promoted: bool) {
    if reg_key.is_empty() {
        return;
    }
    unsafe {
        let path: Vec<u16> = format!("Control Panel\\NotifyIconSettings\\{reg_key}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            0,
            KEY_WRITE,
            &mut hkey,
        )
        .is_ok()
        {
            let val: u32 = if promoted { 1 } else { 0 };
            let bytes = val.to_le_bytes();
            let _ = RegSetValueExW(hkey, w!("IsPromoted"), 0, REG_DWORD, Some(&bytes));
            let _ = RegCloseKey(hkey);
        }
    }
}

struct RegTrayEntry {
    reg_key: String,
    is_promoted: bool,
    is_running: bool,
    clean_tip: String,
    raw_tip_lower: String,
    exe_path: String,
    stem_lower: String,
    pids: Vec<u32>,
    snapshot_icon: Option<IconImage>,
}

fn clean_first_line(s: &str) -> String {
    for line in s.lines() {
        let t = line
            .trim()
            .trim_matches(|c: char| c == '\u{202a}' || c == '\u{202c}' || c == '\u{200e}');
        if !t.is_empty() {
            return t.chars().take(30).collect();
        }
    }
    s.trim().chars().take(30).collect()
}

fn load_reg_entries(
    running: &HashMap<String, Vec<u32>>,
    wic: Option<&IWICImagingFactory>,
    snap_cache: &mut HashMap<String, Option<IconImage>>,
) -> Vec<RegTrayEntry> {
    let mut list = Vec::new();
    unsafe {
        let mut root_key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\NotifyIconSettings"),
            0,
            KEY_READ,
            &mut root_key,
        )
        .is_ok()
        {
            let mut idx: u32 = 0;
            let mut name_buf = [0u16; 256];
            loop {
                let mut name_len = name_buf.len() as u32;
                if RegEnumKeyExW(
                    root_key,
                    idx,
                    windows::core::PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    windows::core::PWSTR::null(),
                    None,
                    None,
                )
                .is_err()
                {
                    break;
                }
                idx += 1;

                let reg_key = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let mut sub_key = HKEY::default();
                if RegOpenKeyExW(root_key, PCWSTR(name_buf.as_ptr()), 0, KEY_READ, &mut sub_key)
                    .is_err()
                {
                    continue;
                }
                let raw_exe = read_reg_string(sub_key, w!("ExecutablePath"));
                let tooltip = read_reg_string(sub_key, w!("InitialTooltip"));
                let is_promoted = read_reg_dword(sub_key, w!("IsPromoted")).unwrap_or(0) != 0;

                let snapshot_icon = if let Some(cached) = snap_cache.get(&reg_key) {
                    cached.clone()
                } else {
                    let decoded = wic.and_then(|factory| {
                        read_reg_binary(sub_key, w!("IconSnapshot"))
                            .and_then(|bytes| decode_png_with_wic(factory, &bytes))
                    });
                    snap_cache.insert(reg_key.clone(), decoded.clone());
                    decoded
                };
                let _ = RegCloseKey(sub_key);

                let Some(raw_exe) = raw_exe else {
                    continue;
                };
                let resolved = resolve_known_folder_path(&raw_exe);
                let lower = resolved.to_ascii_lowercase();
                let file_name = lower.rsplit('\\').next().unwrap_or("");
                let pids = running.get(&lower).cloned().unwrap_or_default();
                let is_running = !pids.is_empty() || file_name == "explorer.exe";
                if !is_running && snapshot_icon.is_none() {
                    continue;
                }
                let stem = file_name.strip_suffix(".exe").unwrap_or(file_name).to_string();
                let clean_tip = clean_first_line(tooltip.as_deref().unwrap_or(&stem));
                let raw_tip_lower = tooltip.unwrap_or_default().to_lowercase();

                list.push(RegTrayEntry {
                    reg_key,
                    is_promoted,
                    is_running,
                    clean_tip,
                    raw_tip_lower,
                    exe_path: resolved,
                    stem_lower: stem,
                    pids,
                    snapshot_icon,
                });
            }
            let _ = RegCloseKey(root_key);
        }
    }
    list
}

fn match_uia_to_reg<'a>(
    uia_name: &str,
    promoted: bool,
    reg_list: &'a [RegTrayEntry],
) -> Option<&'a RegTrayEntry> {
    let u_low = uia_name.to_lowercase();
    let u_first = clean_first_line(uia_name).to_lowercase();

    // 0. Special handling for Windows Explorer's Safely Remove Hardware icon:
    //    `explorer.exe` has a pure-white 24x24 IconSnapshot PNG with empty InitialTooltip!
    if is_usb_tray_name(uia_name) {
        if let Some(exact) = reg_list.iter().find(|r| {
            r.stem_lower == "explorer"
                && r.is_promoted == promoted
                && r.snapshot_icon
                    .as_ref()
                    .map(|ic| ic.is_mono_white)
                    .unwrap_or(false)
        }) {
            return Some(exact);
        }
        if let Some(any_white) = reg_list.iter().find(|r| {
            r.stem_lower == "explorer"
                && r.snapshot_icon
                    .as_ref()
                    .map(|ic| ic.is_mono_white)
                    .unwrap_or(false)
        }) {
            return Some(any_white);
        }
    }

    // 0b. Special handling for Windows Explorer's Bluetooth Devices icon (蓝牙设备):
    //     hosted by `explorer.exe` with empty InitialTooltip and a colored/non-USB IconSnapshot.
    if u_low.contains("蓝牙") || u_low.contains("bluetooth") {
        if let Some(bt_reg) = reg_list.iter().find(|r| {
            r.stem_lower == "explorer"
                && r.is_promoted == promoted
                && r.snapshot_icon
                    .as_ref()
                    .map(|ic| !ic.is_mono_white)
                    .unwrap_or(false)
        }) {
            return Some(bt_reg);
        }
        if let Some(any_bt) = reg_list.iter().find(|r| {
            r.stem_lower == "explorer"
                && r.snapshot_icon
                    .as_ref()
                    .map(|ic| !ic.is_mono_white)
                    .unwrap_or(false)
        }) {
            return Some(any_bt);
        }
    }

    // 1-3. Prefer running user-session processes first; fall back to protected/SYSTEM services
    // (such as NVDisplay.Container.exe) whose exe path cannot be queried by non-elevated OpenProcess.
    for want_running in [true, false] {
        // 1. Exact/strong tooltip match (distinguishes 火绒U盘防护 vs 火绒安全软件 which share HipsTray.exe!)
        for r in reg_list.iter().filter(|r| r.is_running == want_running) {
            if !r.raw_tip_lower.is_empty() {
                let r_first = r.clean_tip.to_lowercase();
                // Compare first 4+ chars or prefix containment so version/date updates in tooltip still match
                let prefix_len = r_first.chars().count().min(u_first.chars().count()).min(6);
                let r_pref: String = r_first.chars().take(prefix_len).collect();
                let u_pref: String = u_first.chars().take(prefix_len).collect();
                if u_low.contains(&r_first)
                    || r.raw_tip_lower.contains(&u_first)
                    || (prefix_len >= 4 && r_pref == u_pref)
                {
                    return Some(r);
                }
            }
        }

        // 2. Executable stem substring match
        for r in reg_list.iter().filter(|r| r.is_running == want_running) {
            if r.stem_lower != "explorer" && r.stem_lower.len() >= 3 && u_low.contains(&r.stem_lower) {
                return Some(r);
            }
        }

        // 3. Common Chinese <-> English executable stem aliases
        let aliases: &[(&str, &[&str])] = &[
            ("微信", &["weixin", "wechat"]),
            ("豆包", &["doubao"]),
            ("火绒", &["hipstray", "huorong"]),
            ("clash", &["clash-verge", "clash"]),
            ("legion", &["lztray", "legion"]),
            ("nvidia", &["nvcontainer", "nvdisplay", "nvidia"]),
            ("x-rite", &["xritecolorassistant", "xrite"]),
            ("qq", &["qq"]),
            ("钉钉", &["dingtalk"]),
            ("飞书", &["feishu", "lark"]),
            ("百度", &["baidunetdisk", "dumate"]),
            ("千问", &["qianwen"]),
            ("defender", &["securityhealthsystray", "microsoftsecurity"]),
            ("安全中心", &["securityhealthsystray", "microsoftsecurity"]),
        ];
        for (kw, stems) in aliases {
            if u_low.contains(kw) {
                for r in reg_list.iter().filter(|r| r.is_running == want_running) {
                    if stems.iter().any(|st| r.stem_lower.contains(st)) {
                        return Some(r);
                    }
                }
            }
        }
    }
    None
}

fn choose_best_icon(
    reg: Option<&RegTrayEntry>,
    reg_list: &[RegTrayEntry],
) -> Option<IconImage> {
    let reg = reg?;
    let is_shared_exe = reg_list
        .iter()
        .filter(|other| other.exe_path.eq_ignore_ascii_case(&reg.exe_path))
        .count()
        > 1;

    // If IconSnapshot exists and is high-res (>= 40px) OR this exe hosts multiple distinct tray icons
    // (like 火绒U盘防护 vs 火绒安全软件) OR exe is explorer.exe / a DriverStore service (NVIDIA),
    // prefer the exact IconSnapshot PNG!
    if let Some(ref snap) = reg.snapshot_icon {
        if snap.width >= 40
            || is_shared_exe
            || reg.stem_lower == "explorer"
            || (!reg.is_running && snap.width >= 24)
        {
            return Some(snap.clone());
        }
    }

    // Otherwise try crisp 256x256 executable icon first, falling back to IconSnapshot
    if !reg.exe_path.is_empty() && reg.stem_lower != "explorer" {
        let (px_opt, _) = get_cached_256_icon(&reg.exe_path);
        if let Some(px256) = px_opt {
            return Some(IconImage {
                width: 256,
                height: 256,
                pixels: px256,
                is_mono_white: false,
            });
        }
    }

    reg.snapshot_icon.clone()
}

fn build_tray_snapshot(
    uia_opt: Option<&IUIAutomation>,
    wic_opt: Option<&IWICImagingFactory>,
    snap_cache: &mut HashMap<String, Option<IconImage>>,
) -> (Option<TrayApp>, Vec<TrayApp>) {
    let running = collect_running_process_map();
    let reg_list = load_reg_entries(&running, wic_opt, snap_cache);

    let mut pinned_usb: Option<TrayApp> = None;
    let mut hidden_apps: Vec<TrayApp> = Vec::new();
    let mut seen_names: Vec<String> = Vec::new();

    if let Some(uia) = uia_opt {
        let uia_items = collect_bridge_notify_elements(uia);
        for (uia_name, promoted, _el) in uia_items {
            let norm = clean_first_line(&uia_name).to_lowercase();
            if seen_names.contains(&norm) {
                continue;
            }
            seen_names.push(norm);

            let is_usb = is_usb_tray_name(&uia_name);
            let reg = match_uia_to_reg(&uia_name, promoted, &reg_list);
            let icon = choose_best_icon(reg, &reg_list);
            let item = TrayApp {
                display_name: clean_first_line(&uia_name),
                uia_name,
                exe_path: reg.map(|r| r.exe_path.clone()).unwrap_or_default(),
                reg_key: reg.map(|r| r.reg_key.clone()).unwrap_or_default(),
                pids: reg.map(|r| r.pids.clone()).unwrap_or_default(),
                is_usb,
                promoted,
                icon,
            };

            if is_usb && promoted {
                // Promoted USB icon sits directly on the TrayBar (just like native Windows 11!)
                pinned_usb = Some(item);
            } else {
                hidden_apps.push(item);
            }
        }
    }

    (pinned_usb, hidden_apps)
}

fn find_live_uia_element(
    uia: &IUIAutomation,
    target_name: &str,
    display_name: &str,
    exe_path: &str,
) -> Option<IUIAutomationElement> {
    let items = collect_bridge_notify_elements(uia);
    if !target_name.is_empty() {
        let target_first = clean_first_line(target_name).to_lowercase();
        for (name, _promoted, el) in &items {
            if name == target_name || clean_first_line(name).to_lowercase() == target_first {
                return Some(el.clone());
            }
        }
    }
    let disp_lower = display_name.trim().to_lowercase();
    if !disp_lower.is_empty() {
        for (name, _promoted, el) in &items {
            let nl = name.to_lowercase();
            if nl.contains(&disp_lower) || disp_lower.contains(&clean_first_line(&nl)) {
                return Some(el.clone());
            }
        }
    }
    let stem = std::path::Path::new(exe_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if stem.len() >= 3 {
        for (name, _promoted, el) in &items {
            if name.to_lowercase().contains(&stem) {
                return Some(el.clone());
            }
        }
    }
    None
}

fn find_best_visible_window_for_pids(pids: &[u32]) -> HWND {
    if pids.is_empty() {
        return HWND::default();
    }
    struct Ctx<'a> {
        pids: &'a [u32],
        best: HWND,
        best_area: i64,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx<'_>);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if !ctx.pids.contains(&pid) {
            return BOOL(1);
        }
        let visible = IsWindowVisible(hwnd).as_bool();
        let iconic = IsIconic(hwnd).as_bool();
        if !visible && !iconic {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return BOOL(1);
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }
        if GetWindowTextLengthW(hwnd) <= 0 {
            return BOOL(1);
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return BOOL(1);
        }
        let w = (r.right - r.left) as i64;
        let h = (r.bottom - r.top) as i64;
        let area = w * h;
        if iconic || (w >= 200 && h >= 120 && area > ctx.best_area) {
            ctx.best = hwnd;
            ctx.best_area = area.max(1);
        }
        BOOL(1)
    }

    unsafe {
        let mut ctx = Ctx {
            pids,
            best: HWND::default(),
            best_area: 0,
        };
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
        ctx.best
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
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        if fg_tid != 0 && fg_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, fg_tid, true);
        }
        if target_tid != 0 && target_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, target_tid, true);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if target_tid != 0 && target_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if fg_tid != 0 && fg_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn collect_visible_popup_hwnds() -> HashSet<isize> {
    struct Ctx {
        set: HashSet<isize>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd).as_bool() {
            let ctx = &mut *(lparam.0 as *mut Ctx);
            ctx.set.insert(hwnd.0 as isize);
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        set: HashSet::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.set
}

fn find_new_popup_menu(before: &HashSet<isize>) -> Option<(HWND, bool)> {
    unsafe {
        if let Ok(menu) = FindWindowW(w!("#32768"), None) {
            if !menu.is_invalid() && IsWindowVisible(menu).as_bool() {
                return Some((menu, false));
            }
        }
        struct Ctx<'a> {
            before: &'a HashSet<isize>,
            own_pid: u32,
            found: Option<HWND>,
        }
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut Ctx<'_>);
            if ctx.before.contains(&(hwnd.0 as isize)) || !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == ctx.own_pid {
                return BOOL(1);
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let is_popup_like = (style & WS_POPUP.0) != 0 || (ex_style & WS_EX_TOPMOST.0) != 0;
            if !is_popup_like {
                return BOOL(1);
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                return BOOL(1);
            }
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if !(50..=560).contains(&w) || !(30..=780).contains(&h) {
                return BOOL(1);
            }
            let mut cls = [0u16; 64];
            let len = GetClassNameW(hwnd, &mut cls);
            if len > 0 {
                let name = String::from_utf16_lossy(&cls[..len as usize]);
                if matches!(
                    name.as_str(),
                    "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "TopLevelWindowForOverflowXamlIsland"
                        | "XamlExplorerHostIslandWindow"
                        | "Progman"
                        | "WorkerW"
                        | "tooltips_class32"
                ) {
                    return BOOL(1);
                }
            }
            ctx.found = Some(hwnd);
            BOOL(0)
        }
        let mut ctx = Ctx {
            before,
            own_pid: GetCurrentProcessId(),
            found: None,
        };
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
        ctx.found.map(|h| (h, true))
    }
}

/// Wait briefly for a native `#32768` Win32 popup menu OR a newly spawned app context menu
/// (Qt/Electron/DirectUI/WinUI) and anchor it right at `(anchor_x, anchor_y)`.
fn reposition_native_popup_menu(
    anchor_x: i32,
    anchor_y: i32,
    before: &HashSet<isize>,
    align_center_above: bool,
) -> bool {
    unsafe {
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        for _ in 0..70 {
            if let Some((menu, is_custom)) = find_new_popup_menu(before) {
                let mut r = RECT::default();
                if GetWindowRect(menu, &mut r).is_ok() {
                    let mw = (r.right - r.left).max(40);
                    let mh = (r.bottom - r.top).max(24);
                    let tx = if align_center_above {
                        (anchor_x - mw / 2).clamp(8, (sw - mw - 8).max(8))
                    } else if anchor_x + mw <= sw - 8 {
                        anchor_x.max(8)
                    } else {
                        (anchor_x - mw).clamp(8, (sw - mw - 8).max(8))
                    };
                    let ty = if align_center_above {
                        (anchor_y - mh - 8).clamp(8, (sh - mh - 8).max(8))
                    } else if anchor_y - mh >= 8 {
                        anchor_y - mh
                    } else {
                        anchor_y.clamp(8, (sh - mh - 8).max(8))
                    };
                    if is_custom {
                        LAST_CUSTOM_POPUP_MENU.store(menu.0 as isize, Ordering::Relaxed);
                    }
                    let _ = SetWindowPos(
                        menu,
                        HWND_TOPMOST,
                        tx,
                        ty,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                return true;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        false
    }
}

fn show_fallback_tray_menu(
    app: &TrayApp,
    anchor_x: i32,
    anchor_y: i32,
    shared: &Arc<Mutex<TraySnapshot>>,
    uia: Option<&IUIAutomation>,
    wic: Option<&IWICImagingFactory>,
    snap_cache: &mut HashMap<String, Option<IconImage>>,
) {
    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(hmenu, MF_STRING, 1, w!("打开 / 显示主窗口"));
        if !app.reg_key.is_empty() {
            let pin_lbl = if app.promoted {
                w!("移回隐藏托盘")
            } else {
                w!("固定到托盘栏")
            };
            let _ = AppendMenuW(hmenu, MF_STRING, 2, pin_lbl);
        }
        if !app.exe_path.is_empty() {
            let _ = AppendMenuW(hmenu, MF_STRING, 3, w!("打开所在位置"));
        }
        if !app.pids.is_empty() {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(hmenu, MF_STRING, 4, w!("退出应用"));
        }

        // TrackPopupMenuEx requires a foreground owner window on the calling thread
        let cls = w!("STATIC");
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            cls,
            w!(""),
            WS_POPUP,
            anchor_x,
            anchor_y,
            1,
            1,
            None,
            None,
            None,
            None,
        )
        .unwrap_or_default();
        if !owner.is_invalid() {
            let _ = SetForegroundWindow(owner);
        }
        let cmd = TrackPopupMenuEx(
            hmenu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
            anchor_x,
            anchor_y,
            owner,
            None,
        );
        let _ = DestroyMenu(hmenu);
        if !owner.is_invalid() {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(owner);
        }

        match cmd.0 as usize {
            1 => {
                let win = find_best_visible_window_for_pids(&app.pids);
                if !win.is_invalid() {
                    force_foreground_window(win);
                } else if !app.exe_path.is_empty() {
                    let wide_exe: Vec<u16> =
                        app.exe_path.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = ShellExecuteW(
                        None,
                        w!("open"),
                        PCWSTR(wide_exe.as_ptr()),
                        None,
                        None,
                        SW_SHOWNORMAL,
                    );
                }
                std::thread::sleep(Duration::from_millis(160));
                expand_stalled_maximized_windows();
            }
            2 => {
                set_notify_icon_promoted(&app.reg_key, !app.promoted);
                std::thread::sleep(Duration::from_millis(180));
                let (pinned_usb, hidden_apps) =
                    build_tray_snapshot(uia, wic, snap_cache);
                if let Ok(mut g) = shared.lock() {
                    g.pinned_usb = pinned_usb;
                    g.hidden_apps = hidden_apps;
                    g.generation = g.generation.wrapping_add(1);
                }
            }
            3 => {
                if !app.exe_path.is_empty() {
                    let arg = format!("/select,\"{}\"", app.exe_path);
                    let wide: Vec<u16> = arg.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = ShellExecuteW(
                        None,
                        w!("open"),
                        w!("explorer.exe"),
                        PCWSTR(wide.as_ptr()),
                        None,
                        SW_SHOWNORMAL,
                    );
                }
            }
            4 => {
                for &pid in &app.pids {
                    if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                        let _ = TerminateProcess(h, 0);
                        let _ = windows::Win32::Foundation::CloseHandle(h);
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
                let (pinned_usb, hidden_apps) =
                    build_tray_snapshot(uia, wic, snap_cache);
                if let Ok(mut g) = shared.lock() {
                    g.pinned_usb = pinned_usb;
                    g.hidden_apps = hidden_apps;
                    g.generation = g.generation.wrapping_add(1);
                }
            }
            _ => {}
        }
    }
}

fn spawn_tray_worker(shared: Arc<Mutex<TraySnapshot>>) -> Sender<TrayCmd> {
    let (tx, rx): (Sender<TrayCmd>, Receiver<TrayCmd>) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: Option<IUIAutomation> =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
        let wic: Option<IWICImagingFactory> =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();
        let mut snap_cache: HashMap<String, Option<IconImage>> = HashMap::new();

        let mut last_refresh = Instant::now() - Duration::from_secs(10);
        loop {
            match rx.recv_timeout(Duration::from_millis(700)) {
                Ok(cmd) => match cmd {
                    TrayCmd::RefreshNow => {
                        let (pinned_usb, hidden_apps) =
                            build_tray_snapshot(uia.as_ref(), wic.as_ref(), &mut snap_cache);
                        if let Ok(mut g) = shared.lock() {
                            g.pinned_usb = pinned_usb;
                            g.hidden_apps = hidden_apps;
                            g.generation = g.generation.wrapping_add(1);
                        }
                        last_refresh = Instant::now();
                    }
                    TrayCmd::SetPromoted { reg_key, promoted } => {
                        set_notify_icon_promoted(&reg_key, promoted);
                        std::thread::sleep(Duration::from_millis(180));
                        let (pinned_usb, hidden_apps) =
                            build_tray_snapshot(uia.as_ref(), wic.as_ref(), &mut snap_cache);
                        if let Ok(mut g) = shared.lock() {
                            g.pinned_usb = pinned_usb;
                            g.hidden_apps = hidden_apps;
                            g.generation = g.generation.wrapping_add(1);
                        }
                        last_refresh = Instant::now();
                    }
                    TrayCmd::InvokeItem {
                        app,
                        anchor_x,
                        anchor_y,
                        is_right_click,
                    } => {
                        let _ = AllowSetForegroundWindow(ASFW_ANY);
                        let before_popups = if app.is_usb || is_right_click {
                            Some(collect_visible_popup_hwnds())
                        } else {
                            None
                        };
                        let mut uia_acted = false;
                        if let Some(ref u) = uia {
                            if let Some(el) = find_live_uia_element(
                                u,
                                &app.uia_name,
                                &app.display_name,
                                &app.exe_path,
                            ) {
                                if is_right_click {
                                    let _ = el.SetFocus();
                                    if let Ok(el3) = el.cast::<IUIAutomationElement3>() {
                                        if el3.ShowContextMenu().is_ok() {
                                            uia_acted = true;
                                        }
                                    }
                                    // For native Windows USB item, Invoke() opens the exact same #32768 eject menu
                                    if !uia_acted && app.is_usb {
                                        if let Ok(p) = el.GetCurrentPattern(UIA_InvokePatternId) {
                                            if let Ok(inv) =
                                                p.cast::<IUIAutomationInvokePattern>()
                                            {
                                                if inv.Invoke().is_ok() {
                                                    uia_acted = true;
                                                }
                                            }
                                        }
                                    }
                                } else if let Ok(p) = el.GetCurrentPattern(UIA_InvokePatternId) {
                                    if let Ok(inv) = p.cast::<IUIAutomationInvokePattern>() {
                                        if inv.Invoke().is_ok() {
                                            uia_acted = true;
                                        }
                                    }
                                }
                            }
                        }

                        if app.is_usb {
                            if let Some(ref before) = before_popups {
                                let _ = reposition_native_popup_menu(anchor_x, anchor_y, before, true);
                            }
                        } else if is_right_click {
                            let menu_opened = if uia_acted {
                                if let Some(ref before) = before_popups {
                                    reposition_native_popup_menu(anchor_x, anchor_y, before, false)
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            if !menu_opened {
                                show_fallback_tray_menu(
                                    &app,
                                    anchor_x,
                                    anchor_y,
                                    &shared,
                                    uia.as_ref(),
                                    wic.as_ref(),
                                    &mut snap_cache,
                                );
                            }
                        } else if uia_acted {
                            std::thread::sleep(Duration::from_millis(130));
                            let win = find_best_visible_window_for_pids(&app.pids);
                            if !win.is_invalid() {
                                force_foreground_window(win);
                            }
                            expand_stalled_maximized_windows();
                            std::thread::sleep(Duration::from_millis(260));
                            expand_stalled_maximized_windows();
                        } else {
                            let win = find_best_visible_window_for_pids(&app.pids);
                            if !win.is_invalid() {
                                force_foreground_window(win);
                            } else if !app.exe_path.is_empty() {
                                let wide_exe: Vec<u16> = app
                                    .exe_path
                                    .encode_utf16()
                                    .chain(std::iter::once(0))
                                    .collect();
                                let parent_dir: Option<Vec<u16>> =
                                    std::path::Path::new(&app.exe_path).parent().map(|p| {
                                        p.to_string_lossy()
                                            .encode_utf16()
                                            .chain(std::iter::once(0))
                                            .collect()
                                    });
                                let dir_ptr = parent_dir
                                    .as_ref()
                                    .map(|v| PCWSTR(v.as_ptr()))
                                    .unwrap_or(PCWSTR::null());
                                let _ = ShellExecuteW(
                                    None,
                                    w!("open"),
                                    PCWSTR(wide_exe.as_ptr()),
                                    None,
                                    dir_ptr,
                                    SW_SHOWNORMAL,
                                );
                            }
                            std::thread::sleep(Duration::from_millis(220));
                            expand_stalled_maximized_windows();
                        }
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }

            if last_refresh.elapsed() >= Duration::from_millis(1600) {
                let (pinned_usb, hidden_apps) =
                    build_tray_snapshot(uia.as_ref(), wic.as_ref(), &mut snap_cache);
                if let Ok(mut g) = shared.lock() {
                    g.pinned_usb = pinned_usb;
                    g.hidden_apps = hidden_apps;
                    g.generation = g.generation.wrapping_add(1);
                }
                last_refresh = Instant::now();
            }
        }
    });
    tx
}

// ============================================================================
// Complete Bottom-Edge TrayBar UI
// Layout: [^ Tray] | [Promoted USB?] | [中/英] | [Audio/Bright] | [Clock Strip] | [Battery] | [Desktop]
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActivePopup {
    None,
    TrayGrid,
    AudioBrightness,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SliderDrag {
    None,
    Volume,
    Brightness,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverZone {
    None,
    Chevron,
    PinnedUsb,
    Ime,
    Audio,
    Clock,
    Battery,
    ShowDesktop,
    PopupApp(usize),
    PopupMuteBtn,
    PopupVolSlider,
    PopupBrtSlider,
}

pub struct TrayBar {
    pub hwnd: HWND,
    text_engine: Option<TrayTextRenderer>,
    pub visible: bool,
    pub popup: ActivePopup,
    pub slider_drag: SliderDrag,
    pub light_theme: bool,
    pub should_close_dock: bool,

    // Background tray state
    worker_shared: Arc<Mutex<TraySnapshot>>,
    worker_tx: Sender<TrayCmd>,
    seen_generation: u64,
    pinned_usb: Option<TrayApp>,
    tray_apps: Vec<TrayApp>,
    icon_cache: HashMap<(String, u32, bool), Vec<u32>>,

    // Drag-to-hide / drag-to-pin USB between bar and ^ overflow (native Windows 11 gesture!)
    dragging_usb_from_bar: bool,
    dragging_usb_from_grid: Option<String>,
    drag_start_pt: POINT,

    // Live native system controllers
    audio: AudioController,
    brightness_ctrl: BrightnessController,
    volume: f32,
    muted: bool,
    brightness: u8,
    ime_mode: ImeMode,
    last_fg_hwnd: HWND,
    time_text: String,
    hover_date_text: String,
    battery: BatteryInfo,

    // Geometry in screen pixels
    win_x: i32,
    win_y: i32,
    win_w: i32,
    win_h: i32,
    pill_x_local: i32,
    pill_y_local: i32,
    pill_w: i32,
    pill_h: i32,

    seg_chevron: (i32, i32),
    seg_usb: Option<(i32, i32)>,
    seg_ime: (i32, i32),
    seg_audio: (i32, i32),
    seg_clock: (i32, i32),
    seg_battery: (i32, i32),
    seg_desktop: (i32, i32),

    popup_x: i32,
    popup_w: i32,
    popup_h: i32,
    popup_cols: usize,
    popup_cell: i32,
    popup_header_h: i32,
    popup_pad: i32,

    hover: HoverZone,
    last_progress: f64,
    last_fast_poll: Instant,
    last_status_poll: Instant,
    needs_redraw: bool,
    surface_ready: bool,

    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    buf_w: i32,
    buf_h: i32,
}

impl Drop for TrayBar {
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

impl TrayBar {
    pub fn create() -> Self {
        unsafe {
            let cls = w!("WinNativeShell_TrayBar");
            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(tray_wnd_proc),
                lpszClassName: cls,
                ..Default::default()
            });

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls,
                w!("TrayBar"),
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
            .expect("Failed to create TrayBar window");

            let (time_text, hover_date_text) = query_local_time_and_date();
            let battery = get_battery_info();
            let mut audio = AudioController::new();
            let (volume, muted) = audio.get_volume();
            let brightness_ctrl = BrightnessController::new();
            let brightness = brightness_ctrl.get();
            let (ime_mode, last_fg_hwnd) = query_foreground_ime_mode(hwnd);

            let worker_shared = Arc::new(Mutex::new(TraySnapshot::default()));
            let worker_tx = spawn_tray_worker(Arc::clone(&worker_shared));
            let _ = worker_tx.send(TrayCmd::RefreshNow);

            Self {
                hwnd,
                text_engine: TrayTextRenderer::new(),
                visible: false,
                popup: ActivePopup::None,
                slider_drag: SliderDrag::None,
                light_theme: false,
                should_close_dock: false,
                worker_shared,
                worker_tx,
                seen_generation: 0,
                pinned_usb: None,
                tray_apps: Vec::new(),
                icon_cache: HashMap::new(),
                dragging_usb_from_bar: false,
                dragging_usb_from_grid: None,
                drag_start_pt: POINT::default(),
                audio,
                brightness_ctrl,
                volume,
                muted,
                brightness,
                ime_mode,
                last_fg_hwnd,
                time_text,
                hover_date_text,
                battery,
                win_x: 0,
                win_y: 0,
                win_w: 1,
                win_h: 1,
                pill_x_local: 0,
                pill_y_local: 0,
                pill_w: 1,
                pill_h: 1,
                seg_chevron: (0, 1),
                seg_usb: None,
                seg_ime: (0, 1),
                seg_audio: (0, 1),
                seg_clock: (0, 1),
                seg_battery: (0, 1),
                seg_desktop: (0, 1),
                popup_x: 0,
                popup_w: 0,
                popup_h: 0,
                popup_cols: 4,
                popup_cell: 48,
                popup_header_h: 32,
                popup_pad: 10,
                hover: HoverZone::None,
                last_progress: -1.0,
                last_fast_poll: Instant::now() - Duration::from_secs(10),
                last_status_poll: Instant::now() - Duration::from_secs(10),
                needs_redraw: true,
                surface_ready: false,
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
        unsafe {
            let mut dpi = GetDpiForWindow(self.hwnd);
            if dpi == 0 {
                dpi = GetDpiForSystem();
            }
            if dpi == 0 {
                1.0
            } else {
                (dpi as f64 / 96.0).clamp(1.0, 3.0)
            }
        }
    }

    pub fn has_popup(&self) -> bool {
        self.popup != ActivePopup::None
    }

    pub fn is_engaged(&self) -> bool {
        if !self.visible {
            return false;
        }
        if self.popup != ActivePopup::None
            || self.slider_drag != SliderDrag::None
            || self.dragging_usb_from_bar
            || self.dragging_usb_from_grid.is_some()
        {
            return true;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.contains_point(pt.x, pt.y)
    }

    pub fn contains_point(&self, sx: i32, sy: i32) -> bool {
        if !self.visible {
            return false;
        }
        let lx = sx - self.win_x;
        let ly = sy - self.win_y;
        let in_pill = lx >= self.pill_x_local
            && lx <= self.pill_x_local + self.pill_w
            && ly >= self.pill_y_local
            && ly <= self.pill_y_local + self.pill_h;
        if in_pill {
            return true;
        }
        if self.popup != ActivePopup::None {
            let in_popup_or_seam = lx >= self.popup_x
                && lx <= self.popup_x + self.popup_w
                && ly >= 0
                && ly <= self.pill_y_local + self.pill_h;
            if in_popup_or_seam {
                return true;
            }
        }
        false
    }

    pub fn close_popup(&mut self) {
        if self.popup != ActivePopup::None || self.slider_drag != SliderDrag::None {
            self.popup = ActivePopup::None;
            self.slider_drag = SliderDrag::None;
            self.hover = HoverZone::None;
            self.needs_redraw = true;
        }
    }

    pub fn hide(&mut self) {
        self.popup = ActivePopup::None;
        self.slider_drag = SliderDrag::None;
        self.dragging_usb_from_bar = false;
        self.dragging_usb_from_grid = None;
        self.hover = HoverZone::None;
        if self.visible {
            self.visible = false;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn sync_worker_snapshot(&mut self) {
        if let Ok(g) = self.worker_shared.try_lock() {
            if g.generation != self.seen_generation {
                self.seen_generation = g.generation;
                let usb_changed = g.pinned_usb.is_some() != self.pinned_usb.is_some();
                self.pinned_usb = g.pinned_usb.clone();
                self.tray_apps = g.hidden_apps.clone();
                if usb_changed || self.popup == ActivePopup::TrayGrid {
                    self.needs_redraw = true;
                }
            }
        }
    }

    pub fn tick(
        &mut self,
        dock_progress: f64,
        search_right_x: i32,
        dock_active: bool,
        light_theme: bool,
        suppress: bool,
    ) {
        if suppress || (!dock_active && dock_progress < 0.04) {
            self.hide();
            return;
        }

        if self.light_theme != light_theme {
            self.light_theme = light_theme;
            self.needs_redraw = true;
        }

        self.sync_worker_snapshot();

        if self.last_fast_poll.elapsed() >= Duration::from_millis(150) {
            self.last_fast_poll = Instant::now();
            let (mode, fg) = query_foreground_ime_mode(self.hwnd);
            if !fg.is_invalid() {
                self.last_fg_hwnd = fg;
            }
            if mode != self.ime_mode {
                self.ime_mode = mode;
                self.needs_redraw = true;
            }
        }

        let wheel_delta = if let Ok(mut w) = WHEEL_DELTA_ACCUM.try_lock() {
            let d = *w;
            *w = 0;
            d
        } else {
            0
        };
        if wheel_delta != 0
            && (self.hover == HoverZone::Audio || self.popup == ActivePopup::AudioBrightness)
        {
            let steps = (wheel_delta as f32) / 120.0;
            let next_vol = (self.volume + steps * 0.02).clamp(0.0, 1.0);
            self.audio.set_volume(next_vol);
            self.volume = next_vol;
            self.muted = false;
            self.needs_redraw = true;
        }

        if self.last_status_poll.elapsed() >= Duration::from_secs(1) {
            self.last_status_poll = Instant::now();
            let (new_time, new_date) = query_local_time_and_date();
            let new_bat = get_battery_info();
            let (vol, muted) = self.audio.get_volume();
            let brt = self.brightness_ctrl.get();

            if new_time != self.time_text
                || new_date != self.hover_date_text
                || new_bat.percent != self.battery.percent
                || new_bat.charging != self.battery.charging
                || new_bat.has_battery != self.battery.has_battery
                || (vol - self.volume).abs() > 0.015
                || muted != self.muted
                || (self.slider_drag == SliderDrag::None && brt != self.brightness)
            {
                self.time_text = new_time;
                self.hover_date_text = new_date;
                self.battery = new_bat;
                if self.slider_drag != SliderDrag::Volume {
                    self.volume = vol;
                    self.muted = muted;
                }
                if self.slider_drag != SliderDrag::Brightness {
                    self.brightness = brt;
                }
                self.needs_redraw = true;
            }
        }

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let new_hover = self.hit_test(pt.x, pt.y);
        if new_hover != self.hover {
            self.hover = new_hover;
            self.needs_redraw = true;
        }

        if !self.visible {
            self.visible = true;
            self.needs_redraw = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            }
        }

        let prog_changed = (dock_progress - self.last_progress).abs() > 0.0004;
        if self.needs_redraw || !self.surface_ready {
            self.last_progress = dock_progress;
            self.needs_redraw = false;
            self.render(dock_progress, search_right_x);
        } else if prog_changed {
            self.last_progress = dock_progress;
            self.update_position_and_alpha(dock_progress, search_right_x);
        }
    }

    fn hit_test(&self, sx: i32, sy: i32) -> HoverZone {
        if !self.visible {
            return HoverZone::None;
        }
        let lx = sx - self.win_x;
        let ly = sy - self.win_y;

        if lx >= self.pill_x_local
            && lx <= self.pill_x_local + self.pill_w
            && ly >= self.pill_y_local
            && ly <= self.pill_y_local + self.pill_h
        {
            let px = lx - self.pill_x_local;
            if px >= self.seg_chevron.0 && px < self.seg_chevron.1 {
                return HoverZone::Chevron;
            }
            if let Some((u0, u1)) = self.seg_usb {
                if px >= u0 && px < u1 {
                    return HoverZone::PinnedUsb;
                }
            }
            if px >= self.seg_ime.0 && px < self.seg_ime.1 {
                return HoverZone::Ime;
            }
            if px >= self.seg_audio.0 && px < self.seg_audio.1 {
                return HoverZone::Audio;
            }
            if px >= self.seg_clock.0 && px < self.seg_clock.1 {
                return HoverZone::Clock;
            }
            if px >= self.seg_battery.0 && px < self.seg_battery.1 {
                return HoverZone::Battery;
            }
            if px >= self.seg_desktop.0 && px <= self.seg_desktop.1 {
                return HoverZone::ShowDesktop;
            }
        }

        if self.popup != ActivePopup::None
            && lx >= self.popup_x
            && lx <= self.popup_x + self.popup_w
            && ly >= 0
            && ly <= self.popup_h
        {
            let plx = lx - self.popup_x;
            match self.popup {
                ActivePopup::TrayGrid => {
                    let gx = plx - self.popup_pad;
                    let gy = ly - self.popup_header_h;
                    if gx >= 0 && gy >= 0 && self.popup_cell > 0 {
                        let col = (gx / self.popup_cell) as usize;
                        let row = (gy / self.popup_cell) as usize;
                        if col < self.popup_cols {
                            let idx = row * self.popup_cols + col;
                            if idx < self.tray_apps.len() {
                                return HoverZone::PopupApp(idx);
                            }
                        }
                    }
                }
                ActivePopup::AudioBrightness => {
                    let scale = self.dpi_scale();
                    let row1_y = (16.0 * scale).round() as i32;
                    let row_h = (36.0 * scale).round() as i32;
                    let row2_y = row1_y + row_h + (8.0 * scale).round() as i32;
                    let icon_hit_w = (42.0 * scale).round() as i32;
                    if ly >= row1_y && ly <= row1_y + row_h {
                        if plx < icon_hit_w {
                            return HoverZone::PopupMuteBtn;
                        } else {
                            return HoverZone::PopupVolSlider;
                        }
                    } else if ly >= row2_y && ly <= row2_y + row_h && plx >= icon_hit_w {
                        return HoverZone::PopupBrtSlider;
                    }
                }
                ActivePopup::None => {}
            }
        }

        HoverZone::None
    }

    pub fn handle_mouse_down(&mut self, sx: i32, sy: i32) -> bool {
        if !self.contains_point(sx, sy) {
            if self.popup != ActivePopup::None {
                self.close_popup();
            }
            return false;
        }
        match self.hit_test(sx, sy) {
            HoverZone::Chevron => {
                if self.popup == ActivePopup::TrayGrid {
                    self.popup = ActivePopup::None;
                } else {
                    let _ = self.worker_tx.send(TrayCmd::RefreshNow);
                    self.popup = ActivePopup::TrayGrid;
                }
                self.needs_redraw = true;
                true
            }
            HoverZone::PinnedUsb => {
                // Record press origin: click invokes native menu on mouse_up; dragging onto ^ hides it!
                self.dragging_usb_from_bar = true;
                self.drag_start_pt = POINT { x: sx, y: sy };
                true
            }
            HoverZone::Ime => {
                self.ime_mode = toggle_foreground_ime_mode(self.last_fg_hwnd, self.ime_mode);
                self.needs_redraw = true;
                true
            }
            HoverZone::Audio => {
                if self.popup == ActivePopup::AudioBrightness {
                    self.popup = ActivePopup::None;
                } else {
                    let (v, m) = self.audio.get_volume();
                    self.volume = v;
                    self.muted = m;
                    self.brightness = self.brightness_ctrl.get();
                    self.popup = ActivePopup::AudioBrightness;
                }
                self.needs_redraw = true;
                true
            }
            HoverZone::Clock => {
                self.popup = ActivePopup::None;
                self.needs_redraw = true;
                send_win_shortcut(VK_N);
                true
            }
            HoverZone::Battery => {
                self.popup = ActivePopup::None;
                self.needs_redraw = true;
                open_settings_uri("ms-settings:powersleep");
                true
            }
            HoverZone::ShowDesktop => {
                self.popup = ActivePopup::None;
                self.should_close_dock = true;
                self.needs_redraw = true;
                let apps = enumerate_running_apps(&[self.hwnd]);
                show_desktop_native(&apps);
                true
            }
            HoverZone::PopupApp(idx) => {
                if let Some(app) = self.tray_apps.get(idx).cloned() {
                    if app.is_usb && !app.reg_key.is_empty() {
                        // Allow dragging USB out of ^ onto the bar, or simple click to invoke native menu
                        self.dragging_usb_from_grid = Some(app.reg_key.clone());
                        self.drag_start_pt = POINT { x: sx, y: sy };
                    } else {
                        let anchor_x = self.win_x + self.popup_x + self.popup_w / 2;
                        let anchor_y = self.win_y + self.pill_y_local;
                        let _ = self.worker_tx.send(TrayCmd::InvokeItem {
                            app,
                            anchor_x,
                            anchor_y,
                            is_right_click: false,
                        });
                    }
                }
                true
            }
            HoverZone::PopupMuteBtn => {
                self.muted = self.audio.toggle_mute();
                self.needs_redraw = true;
                true
            }
            HoverZone::PopupVolSlider => {
                self.slider_drag = SliderDrag::Volume;
                self.update_slider_drag(sx);
                true
            }
            HoverZone::PopupBrtSlider => {
                self.slider_drag = SliderDrag::Brightness;
                self.update_slider_drag(sx);
                true
            }
            HoverZone::None => true,
        }
    }

    pub fn handle_mouse_up(&mut self, sx: i32, sy: i32) {
        self.slider_drag = SliderDrag::None;

        if self.dragging_usb_from_bar {
            self.dragging_usb_from_bar = false;
            let dx = sx - self.drag_start_pt.x;
            let dy = sy - self.drag_start_pt.y;
            let dist = ((dx * dx + dy * dy) as f64).sqrt();
            if dist > 18.0 && self.hit_test(sx, sy) == HoverZone::Chevron {
                // Native Windows 11 gesture: drag USB onto ^ to hide into overflow tray!
                if let Some(ref usb) = self.pinned_usb {
                    if !usb.reg_key.is_empty() {
                        let _ = self.worker_tx.send(TrayCmd::SetPromoted {
                            reg_key: usb.reg_key.clone(),
                            promoted: false,
                        });
                    }
                }
            } else if let Some(usb) = self.pinned_usb.clone() {
                self.popup = ActivePopup::None;
                self.needs_redraw = true;
                let (u0, u1) = self.seg_usb.unwrap_or((0, 40));
                let anchor_x = self.win_x + self.pill_x_local + (u0 + u1) / 2;
                let anchor_y = self.win_y + self.pill_y_local;
                let _ = self.worker_tx.send(TrayCmd::InvokeItem {
                    app: usb,
                    anchor_x,
                    anchor_y,
                    is_right_click: false,
                });
            }
        }

        if let Some(reg_key) = self.dragging_usb_from_grid.take() {
            let dx = sx - self.drag_start_pt.x;
            let dy = sy - self.drag_start_pt.y;
            let dist = ((dx * dx + dy * dy) as f64).sqrt();
            let ly = sy - self.win_y;
            if dist > 20.0 && ly >= self.pill_y_local {
                // Dragged out of ^ down onto the bar -> pin directly on the bar!
                self.popup = ActivePopup::None;
                self.needs_redraw = true;
                let _ = self.worker_tx.send(TrayCmd::SetPromoted {
                    reg_key,
                    promoted: true,
                });
            } else if let Some(usb) = self.tray_apps.iter().find(|a| a.is_usb).cloned() {
                self.popup = ActivePopup::None;
                self.hover = HoverZone::None;
                self.needs_redraw = true;
                let anchor_x = self.win_x + self.pill_x_local + (self.seg_chevron.0 + self.seg_chevron.1) / 2;
                let anchor_y = self.win_y + self.pill_y_local;
                let _ = self.worker_tx.send(TrayCmd::InvokeItem {
                    app: usb,
                    anchor_x,
                    anchor_y,
                    is_right_click: false,
                });
            }
        }
    }

    pub fn update_slider_drag(&mut self, sx: i32) {
        if self.slider_drag == SliderDrag::None || self.popup != ActivePopup::AudioBrightness {
            return;
        }
        let scale = self.dpi_scale();
        let track_x0 = self.win_x + self.popup_x + (44.0 * scale).round() as i32;
        let track_w = (self.popup_w - (92.0 * scale).round() as i32).max(40);
        let t = ((sx - track_x0) as f32 / track_w as f32).clamp(0.0, 1.0);
        match self.slider_drag {
            SliderDrag::Volume => {
                self.volume = t;
                self.muted = false;
                self.audio.set_volume(t);
                self.needs_redraw = true;
            }
            SliderDrag::Brightness => {
                let pct = (t * 100.0).round().clamp(0.0, 100.0) as u8;
                if pct != self.brightness {
                    self.brightness = pct;
                    self.brightness_ctrl.set(pct);
                    self.needs_redraw = true;
                }
            }
            SliderDrag::None => {}
        }
    }

    pub fn handle_right_click(&mut self, sx: i32, sy: i32) -> bool {
        if !self.contains_point(sx, sy) {
            return false;
        }
        match self.hit_test(sx, sy) {
            HoverZone::Chevron => {
                open_settings_uri("ms-settings:taskbar");
                self.popup = ActivePopup::None;
                self.needs_redraw = true;
                true
            }
            HoverZone::PinnedUsb => {
                if let Some(usb) = self.pinned_usb.clone() {
                    let (u0, u1) = self.seg_usb.unwrap_or((0, 40));
                    let anchor_x = self.win_x + self.pill_x_local + (u0 + u1) / 2;
                    let anchor_y = self.win_y + self.pill_y_local;
                    let _ = self.worker_tx.send(TrayCmd::InvokeItem {
                        app: usb,
                        anchor_x,
                        anchor_y,
                        is_right_click: true,
                    });
                }
                true
            }
            HoverZone::Ime => {
                send_win_shortcut(VK_SPACE);
                true
            }
            HoverZone::Audio => {
                self.muted = self.audio.toggle_mute();
                self.needs_redraw = true;
                true
            }
            HoverZone::Clock => {
                open_settings_uri("ms-settings:dateandtime");
                true
            }
            HoverZone::Battery => {
                open_settings_uri("ms-settings:batterysaver");
                true
            }
            HoverZone::PopupApp(idx) => {
                if let Some(app) = self.tray_apps.get(idx).cloned() {
                    let _ = self.worker_tx.send(TrayCmd::InvokeItem {
                        app,
                        anchor_x: sx,
                        anchor_y: sy,
                        is_right_click: true,
                    });
                }
                true
            }
            _ => true,
        }
    }

    fn get_scaled_icon(&mut self, key: &str, img: &IconImage, size: u32) -> Vec<u32> {
        let needs_dark_tint = self.light_theme && img.is_mono_white;
        let cache_key = (key.to_string(), size, needs_dark_tint);
        if let Some(v) = self.icon_cache.get(&cache_key) {
            return v.clone();
        }
        let mut scaled = resample_lanczos3_any(&img.pixels, img.width, img.height, size);
        sharpen_premul(&mut scaled, size as usize, 0.25);
        if needs_dark_tint {
            tint_dark_slate(&mut scaled);
        }
        if self.icon_cache.len() > 160 {
            self.icon_cache.clear();
        }
        self.icon_cache.insert(cache_key, scaled.clone());
        scaled
    }

    fn ensure_surface(&mut self, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        if self.buf_w == w && self.buf_h == h && !self.mem_dc.is_invalid() && !self.bits.is_null()
        {
            return true;
        }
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

    fn update_position_and_alpha(&mut self, dock_progress: f64, search_right_x: i32) {
        if !self.surface_ready || self.mem_dc.is_invalid() {
            return;
        }
        let scale = self.dpi_scale();
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let target_x = search_right_x + (10.0 * scale).round() as i32;
        let max_x = (screen_w - self.win_w - (14.0 * scale).round() as i32).max(12);
        self.win_x = target_x.min(max_x);

        let alpha = (dock_progress.clamp(0.0, 1.0) * 255.0).round() as u8;
        unsafe {
            let pt_dst = POINT {
                x: self.win_x,
                y: self.win_y,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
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

    fn render(&mut self, dock_progress: f64, search_right_x: i32) {
        let scale = self.dpi_scale();
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };

        let pill_h = (48.0 * scale).round() as i32;
        let chev_w = (40.0 * scale).round() as i32;
        let usb_w = (38.0 * scale).round() as i32;
        let ime_w = (38.0 * scale).round() as i32;
        let audio_w = (38.0 * scale).round() as i32;
        let clock_w = (128.0 * scale).round() as i32;
        let bat_w = if self.battery.has_battery {
            (84.0 * scale).round() as i32
        } else {
            (46.0 * scale).round() as i32
        };
        let desk_w = (18.0 * scale).round() as i32;

        let mut cursor = 0;
        let seg_chevron = (cursor, cursor + chev_w);
        cursor += chev_w;

        let seg_usb = if self.pinned_usb.is_some() {
            let s = (cursor, cursor + usb_w);
            cursor += usb_w;
            Some(s)
        } else {
            None
        };
        let seg_ime = (cursor, cursor + ime_w);
        cursor += ime_w;
        let seg_audio = (cursor, cursor + audio_w);
        cursor += audio_w;
        let seg_clock = (cursor, cursor + clock_w);
        cursor += clock_w;
        let seg_battery = (cursor, cursor + bat_w);
        cursor += bat_w;
        let seg_desktop = (cursor, cursor + desk_w);
        cursor += desk_w;

        let pill_w = cursor;
        let bottom_margin = (12.0 * scale).round() as i32;
        let gap_above_pill = (8.0 * scale).round() as i32;

        let popup_pad = (10.0 * scale).round() as i32;
        let popup_cell = (50.0 * scale).round() as i32;
        let popup_header_h = (32.0 * scale).round() as i32;
        let cols: usize = 4;
        let rows: usize = if self.tray_apps.is_empty() {
            1
        } else {
            ((self.tray_apps.len() + cols - 1) / cols).clamp(1, 5)
        };

        let (popup_x, popup_w, popup_h) = match self.popup {
            ActivePopup::TrayGrid => {
                let pw = popup_pad * 2 + (cols as i32) * popup_cell;
                let ph = popup_header_h + (rows as i32) * popup_cell + popup_pad;
                (0, pw, ph)
            }
            ActivePopup::AudioBrightness => {
                let pw = (252.0 * scale).round() as i32;
                let ph = (102.0 * scale).round() as i32;
                let center = (seg_audio.0 + seg_audio.1) / 2;
                let px = (center - pw / 2).clamp(0, (pill_w - pw).max(0));
                (px, pw, ph)
            }
            ActivePopup::None => (0, 0, 0),
        };

        let has_upper_card = popup_h > 0;
        let win_w = pill_w.max(popup_x + popup_w);
        let (win_h, pill_y_local) = if has_upper_card {
            (popup_h + gap_above_pill + pill_h, popup_h + gap_above_pill)
        } else {
            (pill_h, 0)
        };
        let pill_x_local = 0;

        let target_x = search_right_x + (10.0 * scale).round() as i32;
        let max_x = (screen_w - win_w - (14.0 * scale).round() as i32).max(12);
        let win_x = target_x.min(max_x);
        let win_y = (screen_h - bottom_margin - win_h).max(12);

        self.win_x = win_x;
        self.win_y = win_y;
        self.win_w = win_w;
        self.win_h = win_h;
        self.pill_x_local = pill_x_local;
        self.pill_y_local = pill_y_local;
        self.pill_w = pill_w;
        self.pill_h = pill_h;
        self.seg_chevron = seg_chevron;
        self.seg_usb = seg_usb;
        self.seg_ime = seg_ime;
        self.seg_audio = seg_audio;
        self.seg_clock = seg_clock;
        self.seg_battery = seg_battery;
        self.seg_desktop = seg_desktop;
        self.popup_x = popup_x;
        self.popup_w = popup_w;
        self.popup_h = popup_h;
        self.popup_cols = cols;
        self.popup_cell = popup_cell;
        self.popup_header_h = popup_header_h;
        self.popup_pad = popup_pad;

        // Pre-scale pinned USB icon (22dp) + TrayGrid icons (28dp) before locking buffer
        let usb_icon_sz = (20.0 * scale).round().max(16.0) as u32;
        let pinned_usb_px = self.pinned_usb.clone().and_then(|usb| {
            usb.icon.as_ref().map(|ic| {
                let key = format!("usb:{}:{}", usb.reg_key, usb.display_name);
                self.get_scaled_icon(&key, ic, usb_icon_sz)
            })
        });

        let icon_sz = (28.0 * scale).round().max(18.0) as u32;
        let mut scaled_icons: Vec<Option<Vec<u32>>> = Vec::new();
        if self.popup == ActivePopup::TrayGrid {
            let max_items = cols * rows;
            let snap: Vec<(String, Option<IconImage>)> = self
                .tray_apps
                .iter()
                .take(max_items)
                .map(|a| {
                    let key = format!("{}:{}:{}", a.reg_key, a.exe_path, a.display_name);
                    (key, a.icon.clone())
                })
                .collect();
            for (k, ic_opt) in snap {
                if let Some(ref ic) = ic_opt {
                    scaled_icons.push(Some(self.get_scaled_icon(&k, ic, icon_sz)));
                } else {
                    scaled_icons.push(None);
                }
            }
        }

        let const_alpha = (dock_progress.clamp(0.0, 1.0) * 255.0).round() as u8;
        if !self.ensure_surface(win_w, win_h) {
            return;
        }

        unsafe {
            let px = std::slice::from_raw_parts_mut(self.bits, (win_w * win_h) as usize);
            px.fill(0);

            let radius = 16.0 * scale;
            let (bg_r, bg_g, bg_b, bg_a) = if self.light_theme {
                (248u32, 250u32, 252u32, 172u32)
            } else {
                (22u32, 24u32, 30u32, 162u32)
            };
            let (bd_r, bd_g, bd_b, bd_a) = if self.light_theme {
                (255u32, 255u32, 255u32, 195u32)
            } else {
                (225u32, 238u32, 255u32, 95u32)
            };
            let div_col = if self.light_theme {
                (15u32, 23u32, 42u32, 28u32)
            } else {
                (255u32, 255u32, 255u32, 32u32)
            };
            let hov_col = if self.light_theme {
                (15u32, 23u32, 42u32, 22u32)
            } else {
                (255u32, 255u32, 255u32, 28u32)
            };
            let active_col = if self.light_theme {
                (14u32, 165u32, 233u32, 46u32)
            } else {
                (56u32, 189u32, 248u32, 66u32)
            };
            let ico_rgb = if self.light_theme {
                (30u32, 41u32, 59u32)
            } else {
                (240u32, 244u32, 250u32)
            };

            let frosted_opt = get_frosted_atlas();

            // 1. Bottom Tray Pill Container (Apple Vibrancy + 33px Gaussian Frosted Glass)
            if let Some(ref atlas) = frosted_opt {
                atlas.draw_frosted_rounded_rect(
                    px,
                    win_w,
                    win_h,
                    win_x,
                    win_y,
                    pill_x_local,
                    pill_y_local,
                    pill_w,
                    pill_h,
                    radius,
                    (bd_r, bd_g, bd_b, bd_a),
                );
            } else {
                draw_rounded_rect(
                    px,
                    win_w,
                    win_h,
                    pill_x_local,
                    pill_y_local,
                    pill_w,
                    pill_h,
                    radius,
                    (bg_r, bg_g, bg_b, bg_a),
                    Some((bd_r, bd_g, bd_b, bd_a)),
                );
            }

            let inset = (5.0 * scale).round() as i32;
            let draw_seg_hl = |buf: &mut [u32], s0: i32, s1: i32, is_active: bool, is_hov: bool| {
                if is_active || is_hov {
                    let col = if is_active { active_col } else { hov_col };
                    draw_rounded_rect(
                        buf,
                        win_w,
                        win_h,
                        pill_x_local + s0 + (3.0 * scale) as i32,
                        pill_y_local + inset,
                        (s1 - s0) - (6.0 * scale) as i32,
                        pill_h - inset * 2,
                        10.0 * scale,
                        col,
                        None,
                    );
                }
            };

            draw_seg_hl(
                px,
                seg_chevron.0,
                seg_chevron.1,
                self.popup == ActivePopup::TrayGrid,
                self.hover == HoverZone::Chevron,
            );
            if let Some((u0, u1)) = seg_usb {
                draw_seg_hl(px, u0, u1, false, self.hover == HoverZone::PinnedUsb);
            }
            draw_seg_hl(
                px,
                seg_ime.0,
                seg_ime.1,
                self.ime_mode == ImeMode::Chinese,
                self.hover == HoverZone::Ime,
            );
            draw_seg_hl(
                px,
                seg_audio.0,
                seg_audio.1,
                self.popup == ActivePopup::AudioBrightness,
                self.hover == HoverZone::Audio,
            );
            draw_seg_hl(
                px,
                seg_battery.0,
                seg_battery.1,
                false,
                self.hover == HoverZone::Battery,
            );

            let clock_bg = if self.hover == HoverZone::Clock {
                active_col
            } else if self.light_theme {
                (15u32, 23u32, 42u32, 12u32)
            } else {
                (255u32, 255u32, 255u32, 15u32)
            };
            draw_rounded_rect(
                px,
                win_w,
                win_h,
                pill_x_local + seg_clock.0 + (4.0 * scale) as i32,
                pill_y_local + (6.0 * scale) as i32,
                (seg_clock.1 - seg_clock.0) - (8.0 * scale) as i32,
                pill_h - (12.0 * scale) as i32,
                10.0 * scale,
                clock_bg,
                None,
            );

            if self.hover == HoverZone::ShowDesktop {
                draw_rounded_rect(
                    px,
                    win_w,
                    win_h,
                    pill_x_local + seg_desktop.0,
                    pill_y_local + inset,
                    (seg_desktop.1 - seg_desktop.0) - (3.0 * scale) as i32,
                    pill_h - inset * 2,
                    6.0 * scale,
                    active_col,
                    None,
                );
            }

            let div_pad = (13.0 * scale).round() as i32;
            for &x_div in &[
                seg_chevron.1,
                seg_ime.0,
                seg_audio.0,
                seg_clock.0,
                seg_battery.0,
                seg_desktop.0,
            ] {
                draw_vline(
                    px,
                    win_w,
                    win_h,
                    pill_x_local + x_div,
                    pill_y_local + div_pad,
                    pill_y_local + pill_h - div_pad,
                    div_col,
                );
            }

            // Chevron (^ / v)
            let chev_cx = (pill_x_local + (seg_chevron.0 + seg_chevron.1) / 2) as f64;
            let chev_cy = (pill_y_local + pill_h / 2) as f64;
            let arm = 5.0 * scale;
            let dy = if self.popup == ActivePopup::TrayGrid {
                -2.4 * scale
            } else {
                2.4 * scale
            };
            let thick = (1.65 * scale).max(1.2);
            draw_aa_line(
                px,
                win_w,
                win_h,
                chev_cx - arm,
                chev_cy + dy,
                chev_cx,
                chev_cy - dy,
                thick,
                (ico_rgb.0, ico_rgb.1, ico_rgb.2, 235),
            );
            draw_aa_line(
                px,
                win_w,
                win_h,
                chev_cx,
                chev_cy - dy,
                chev_cx + arm,
                chev_cy + dy,
                thick,
                (ico_rgb.0, ico_rgb.1, ico_rgb.2, 235),
            );

            // Real Windows 11 Safely Remove Hardware USB icon (if promoted outside ^)
            if let Some((u0, u1)) = seg_usb {
                let ucx = pill_x_local + (u0 + u1) / 2;
                let ucy = pill_y_local + pill_h / 2;
                if let Some(ref usb_px) = pinned_usb_px {
                    blit_premul_argb(
                        px,
                        win_w,
                        usb_px,
                        ucx - (usb_icon_sz as i32) / 2,
                        ucy - (usb_icon_sz as i32) / 2,
                        usb_icon_sz as i32,
                    );
                } else {
                    draw_native_usb_plug_icon(px, win_w, win_h, ucx, ucy, scale, ico_rgb);
                }
            }

            // Speaker icon
            let aud_cx = pill_x_local + (seg_audio.0 + seg_audio.1) / 2;
            let aud_cy = pill_y_local + pill_h / 2;
            draw_speaker_icon(
                px,
                win_w,
                win_h,
                aud_cx,
                aud_cy,
                scale,
                self.volume,
                self.muted,
                ico_rgb,
            );

            // Battery icon
            let bat_x = pill_x_local + seg_battery.0 + (10.0 * scale).round() as i32;
            let bat_body_w = (22.0 * scale).round() as i32;
            let bat_body_h = (12.0 * scale).round() as i32;
            let bat_y = pill_y_local + (pill_h - bat_body_h) / 2;
            draw_battery_icon(
                px,
                win_w,
                win_h,
                bat_x,
                bat_y,
                bat_body_w,
                bat_body_h,
                self.battery.percent,
                self.battery.charging,
                self.light_theme,
                scale,
            );

            // Show Desktop sliver
            let desk_cx = pill_x_local + (seg_desktop.0 + seg_desktop.1) / 2;
            draw_vline(
                px,
                win_w,
                win_h,
                desk_cx,
                pill_y_local + (16.0 * scale) as i32,
                pill_y_local + pill_h - (16.0 * scale) as i32,
                (ico_rgb.0, ico_rgb.1, ico_rgb.2, 90),
            );

            // 2. Upward Popup Card (only when clicked open — NEVER on hover)
            if has_upper_card {
                if let Some(ref atlas) = frosted_opt {
                    atlas.draw_frosted_rounded_rect(
                        px,
                        win_w,
                        win_h,
                        win_x,
                        win_y,
                        popup_x,
                        0,
                        popup_w,
                        popup_h,
                        radius,
                        (bd_r, bd_g, bd_b, bd_a),
                    );
                } else {
                    draw_rounded_rect(
                        px,
                        win_w,
                        win_h,
                        popup_x,
                        0,
                        popup_w,
                        popup_h,
                        radius,
                        (bg_r, bg_g, bg_b, (bg_a + 16).min(242)),
                        Some((bd_r, bd_g, bd_b, bd_a)),
                    );
                }

                match self.popup {
                    ActivePopup::TrayGrid => {
                        draw_hline(
                            px,
                            win_w,
                            win_h,
                            popup_x,
                            popup_x + popup_w,
                            popup_header_h,
                            div_col,
                        );
                        let max_items = cols * rows;
                        for (i, app) in self.tray_apps.iter().take(max_items).enumerate() {
                            let col = (i % cols) as i32;
                            let row = (i / cols) as i32;
                            let cx = popup_x + popup_pad + col * popup_cell;
                            let cy = popup_header_h + row * popup_cell;
                            if self.hover == HoverZone::PopupApp(i) {
                                draw_rounded_rect(
                                    px,
                                    win_w,
                                    win_h,
                                    cx + (3.0 * scale) as i32,
                                    cy + (3.0 * scale) as i32,
                                    popup_cell - (6.0 * scale) as i32,
                                    popup_cell - (6.0 * scale) as i32,
                                    10.0 * scale,
                                    hov_col,
                                    None,
                                );
                            }
                            let ix = cx + (popup_cell - icon_sz as i32) / 2;
                            let iy = cy + (popup_cell - icon_sz as i32) / 2;
                            if let Some(Some(ref icon_px)) = scaled_icons.get(i) {
                                blit_premul_argb(px, win_w, icon_px, ix, iy, icon_sz as i32);
                            } else if app.is_usb {
                                draw_native_usb_plug_icon(
                                    px,
                                    win_w,
                                    win_h,
                                    cx + popup_cell / 2,
                                    cy + popup_cell / 2,
                                    scale * 1.15,
                                    ico_rgb,
                                );
                            } else {
                                draw_rounded_rect(
                                    px,
                                    win_w,
                                    win_h,
                                    ix,
                                    iy,
                                    icon_sz as i32,
                                    icon_sz as i32,
                                    8.0 * scale,
                                    (71, 85, 105, 180),
                                    None,
                                );
                            }
                        }
                    }
                    ActivePopup::AudioBrightness => {
                        let row1_y = (16.0 * scale).round() as i32;
                        let row_h = (32.0 * scale).round() as i32;
                        let row2_y = row1_y + row_h + (8.0 * scale).round() as i32;

                        if self.hover == HoverZone::PopupMuteBtn {
                            draw_rounded_rect(
                                px,
                                win_w,
                                win_h,
                                popup_x + (8.0 * scale) as i32,
                                row1_y,
                                (32.0 * scale) as i32,
                                row_h,
                                8.0 * scale,
                                hov_col,
                                None,
                            );
                        }
                        draw_speaker_icon(
                            px,
                            win_w,
                            win_h,
                            popup_x + (24.0 * scale) as i32,
                            row1_y + row_h / 2,
                            scale,
                            self.volume,
                            self.muted,
                            ico_rgb,
                        );
                        draw_sun_icon(
                            px,
                            win_w,
                            win_h,
                            popup_x + (24.0 * scale) as i32,
                            row2_y + row_h / 2,
                            scale,
                            ico_rgb,
                        );

                        let track_x = popup_x + (44.0 * scale).round() as i32;
                        let track_w = (popup_w - (92.0 * scale).round() as i32).max(40);
                        let track_h = (6.0 * scale).round().max(4.0) as i32;
                        let track_bg = if self.light_theme {
                            (15u32, 23u32, 42u32, 36u32)
                        } else {
                            (255u32, 255u32, 255u32, 42u32)
                        };
                        let accent = (56u32, 189u32, 248u32, 235u32);

                        let ty1 = row1_y + (row_h - track_h) / 2;
                        draw_rounded_rect(
                            px,
                            win_w,
                            win_h,
                            track_x,
                            ty1,
                            track_w,
                            track_h,
                            3.0 * scale,
                            track_bg,
                            None,
                        );
                        let v_ratio = if self.muted { 0.0 } else { self.volume };
                        let vw = ((track_w as f32) * v_ratio).round() as i32;
                        if vw > 0 {
                            draw_rounded_rect(
                                px,
                                win_w,
                                win_h,
                                track_x,
                                ty1,
                                vw.max(track_h),
                                track_h,
                                3.0 * scale,
                                accent,
                                None,
                            );
                        }
                        let knob_r = (6.5 * scale).round() as i32;
                        draw_rounded_rect(
                            px,
                            win_w,
                            win_h,
                            track_x + vw - knob_r,
                            row1_y + row_h / 2 - knob_r,
                            knob_r * 2,
                            knob_r * 2,
                            knob_r as f64,
                            (255, 255, 255, 250),
                            Some((14, 165, 233, 200)),
                        );

                        let ty2 = row2_y + (row_h - track_h) / 2;
                        draw_rounded_rect(
                            px,
                            win_w,
                            win_h,
                            track_x,
                            ty2,
                            track_w,
                            track_h,
                            3.0 * scale,
                            track_bg,
                            None,
                        );
                        let b_ratio = (self.brightness.min(100) as f32) / 100.0;
                        let bw = ((track_w as f32) * b_ratio).round() as i32;
                        if bw > 0 {
                            draw_rounded_rect(
                                px,
                                win_w,
                                win_h,
                                track_x,
                                ty2,
                                bw.max(track_h),
                                track_h,
                                3.0 * scale,
                                accent,
                                None,
                            );
                        }
                        draw_rounded_rect(
                            px,
                            win_w,
                            win_h,
                            track_x + bw - knob_r,
                            row2_y + row_h / 2 - knob_r,
                            knob_r * 2,
                            knob_r * 2,
                            knob_r as f64,
                            (255, 255, 255, 250),
                            Some((14, 165, 233, 200)),
                        );
                    }
                    ActivePopup::None => {}
                }
            }

            // 3. DirectWrite Crisp Text Pass
            let _ = GdiFlush();
            if let Some(ref te) = self.text_engine {
                let bind_rect = RECT {
                    left: 0,
                    top: 0,
                    right: win_w,
                    bottom: win_h,
                };
                if te.target.BindDC(self.mem_dc, &bind_rect).is_ok() {
                    te.target.BeginDraw();
                    let text_primary = if self.light_theme {
                        D2D1_COLOR_F {
                            r: 0.08,
                            g: 0.10,
                            b: 0.14,
                            a: 1.0,
                        }
                    } else {
                        D2D1_COLOR_F {
                            r: 0.96,
                            g: 0.97,
                            b: 0.99,
                            a: 1.0,
                        }
                    };
                    let text_secondary = if self.light_theme {
                        D2D1_COLOR_F {
                            r: 0.30,
                            g: 0.35,
                            b: 0.43,
                            a: 1.0,
                        }
                    } else {
                        D2D1_COLOR_F {
                            r: 0.74,
                            g: 0.78,
                            b: 0.86,
                            a: 1.0,
                        }
                    };
                    let text_accent = if self.light_theme {
                        D2D1_COLOR_F {
                            r: 0.01,
                            g: 0.48,
                            b: 0.76,
                            a: 1.0,
                        }
                    } else {
                        D2D1_COLOR_F {
                            r: 0.38,
                            g: 0.82,
                            b: 0.99,
                            a: 1.0,
                        }
                    };

                    // IME Indicator ("中" / "英")
                    let ime_str = match self.ime_mode {
                        ImeMode::Chinese => "中",
                        ImeMode::English => "英",
                    };
                    let ime_col = if self.ime_mode == ImeMode::Chinese {
                        text_accent
                    } else {
                        text_primary
                    };
                    te.draw_text(
                        ime_str,
                        (pill_x_local + seg_ime.0) as f32,
                        pill_y_local as f32,
                        (seg_ime.1 - seg_ime.0) as f32,
                        pill_h as f32,
                        (13.5 * scale) as f32,
                        DWRITE_FONT_WEIGHT_BOLD,
                        ime_col,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );

                    // Long Clock Strip: HH:MM normally, "MM月DD日 周X" on hover
                    let (clock_str, clock_font_sz) = if self.hover == HoverZone::Clock {
                        (self.hover_date_text.as_str(), (12.5 * scale) as f32)
                    } else {
                        (self.time_text.as_str(), (14.5 * scale) as f32)
                    };
                    te.draw_text(
                        clock_str,
                        (pill_x_local + seg_clock.0) as f32,
                        pill_y_local as f32,
                        (seg_clock.1 - seg_clock.0) as f32,
                        pill_h as f32,
                        clock_font_sz,
                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                        text_primary,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );

                    if self.battery.has_battery {
                        let bat_txt = format!("{}%", self.battery.percent);
                        let txt_x = (bat_x + bat_body_w + (6.0 * scale).round() as i32) as f32;
                        let txt_w =
                            ((pill_x_local + seg_battery.1) as f32 - txt_x - (4.0 * scale) as f32)
                                .max(16.0);
                        te.draw_text(
                            &bat_txt,
                            txt_x,
                            pill_y_local as f32,
                            txt_w,
                            pill_h as f32,
                            (12.5 * scale) as f32,
                            DWRITE_FONT_WEIGHT_MEDIUM,
                            text_primary,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                    }

                    match self.popup {
                        ActivePopup::TrayGrid => {
                            let header_label = match self.hover {
                                HoverZone::PopupApp(idx) => self
                                    .tray_apps
                                    .get(idx)
                                    .map(|a| a.display_name.as_str())
                                    .unwrap_or("隐藏的托盘应用"),
                                _ => "系统托盘 · 左键打开 / 右键菜单",
                            };
                            te.draw_text(
                                header_label,
                                (popup_x as f32) + (12.0 * scale) as f32,
                                0.0,
                                (popup_w as f32 - 24.0 * scale as f32).max(40.0),
                                popup_header_h as f32,
                                (11.8 * scale) as f32,
                                DWRITE_FONT_WEIGHT_MEDIUM,
                                text_secondary,
                                DWRITE_TEXT_ALIGNMENT_LEADING,
                            );

                            if self.tray_apps.is_empty() {
                                te.draw_text(
                                    "暂无隐藏托盘应用",
                                    popup_x as f32,
                                    popup_header_h as f32,
                                    popup_w as f32,
                                    (popup_h - popup_header_h) as f32,
                                    (12.0 * scale) as f32,
                                    DWRITE_FONT_WEIGHT_MEDIUM,
                                    text_secondary,
                                    DWRITE_TEXT_ALIGNMENT_CENTER,
                                );
                            }
                        }
                        ActivePopup::AudioBrightness => {
                            let row1_y = (16.0 * scale).round() as f32;
                            let row_h = (32.0 * scale).round() as f32;
                            let row2_y = row1_y + row_h + (8.0 * scale).round() as f32;
                            let val_x = (popup_x + popup_w - (44.0 * scale) as i32) as f32;
                            let val_w = (34.0 * scale) as f32;

                            let vol_pct = if self.muted {
                                "静音".to_string()
                            } else {
                                format!("{}%", (self.volume * 100.0).round() as i32)
                            };
                            te.draw_text(
                                &vol_pct,
                                val_x,
                                row1_y,
                                val_w,
                                row_h,
                                (11.5 * scale) as f32,
                                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                text_secondary,
                                DWRITE_TEXT_ALIGNMENT_TRAILING,
                            );
                            let brt_pct = format!("{}%", self.brightness);
                            te.draw_text(
                                &brt_pct,
                                val_x,
                                row2_y,
                                val_w,
                                row_h,
                                (11.5 * scale) as f32,
                                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                text_secondary,
                                DWRITE_TEXT_ALIGNMENT_TRAILING,
                            );
                        }
                        ActivePopup::None => {}
                    }

                    let _ = te.target.EndDraw(None, None);
                }
            }

            // 4. Commit layered window with hardware SourceConstantAlpha
            let pt_dst = POINT { x: win_x, y: win_y };
            let size = SIZE {
                cx: win_w,
                cy: win_h,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: const_alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pt_dst),
                Some(&size),
                self.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            self.surface_ready = true;
        }
    }
}

fn query_local_time_and_date() -> (String, String) {
    let st = unsafe { GetLocalTime() };
    let weekday = match st.wDayOfWeek {
        0 => "周日",
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        6 => "周六",
        _ => "",
    };
    (
        format!("{:02}:{:02}", st.wHour, st.wMinute),
        format!("{}月{}日 {}", st.wMonth, st.wDay, weekday),
    )
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
        if let Ok(mut acc) = WHEEL_DELTA_ACCUM.lock() {
            *acc += delta;
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// ============================================================================
// Software Anti-Aliased Vector Icons & Primitives
// ============================================================================

#[inline]
fn blend_pixel(dst: &mut u32, r: u32, g: u32, b: u32, a: u32) {
    if a == 0 {
        return;
    }
    let inv = 255 - a;
    let da = (*dst >> 24) & 0xFF;
    let dr = (*dst >> 16) & 0xFF;
    let dg = (*dst >> 8) & 0xFF;
    let db = *dst & 0xFF;
    let sr = (r * a + 127) / 255;
    let sg = (g * a + 127) / 255;
    let sb = (b * a + 127) / 255;
    let oa = a + (da * inv + 127) / 255;
    let or = sr + (dr * inv + 127) / 255;
    let og = sg + (dg * inv + 127) / 255;
    let ob = sb + (db * inv + 127) / 255;
    *dst = (oa.min(255) << 24) | (or.min(255) << 16) | (og.min(255) << 8) | ob.min(255);
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: f64,
    fill: (u32, u32, u32, u32),
    border: Option<(u32, u32, u32, u32)>,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = radius.min(w as f64 * 0.5).min(h as f64 * 0.5);
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(buf_w);
    let y1 = (y + h).min(buf_h);
    let cx_min = x as f64 + r;
    let cx_max = (x + w) as f64 - r;
    let cy_min = y as f64 + r;
    let cy_max = (y + h) as f64 - r;

    for py in y0..y1 {
        let fy = py as f64 + 0.5;
        let dy = if fy < cy_min {
            cy_min - fy
        } else if fy > cy_max {
            fy - cy_max
        } else {
            0.0
        };
        let row = (py * buf_w) as usize;
        for px_i in x0..x1 {
            let fx = px_i as f64 + 0.5;
            let dx = if fx < cx_min {
                cx_min - fx
            } else if fx > cx_max {
                fx - cx_max
            } else {
                0.0
            };
            let dist = if dx > 0.0 || dy > 0.0 {
                (dx * dx + dy * dy).sqrt() - r
            } else {
                let d_edge = (fx - x as f64)
                    .min((x + w) as f64 - fx)
                    .min(fy - y as f64)
                    .min((y + h) as f64 - fy);
                -d_edge
            };

            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let fa = ((fill.3 as f64) * cov) as u32;
            blend_pixel(&mut px[row + px_i as usize], fill.0, fill.1, fill.2, fa);

            if let Some(bd) = border {
                if dist > -1.4 && dist < 0.6 {
                    let bcov = (1.0 - (dist + 0.4).abs()).clamp(0.0, 1.0);
                    let ba = ((bd.3 as f64) * bcov) as u32;
                    blend_pixel(&mut px[row + px_i as usize], bd.0, bd.1, bd.2, ba);
                }
            }
        }
    }
}

fn draw_hline(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x0: i32,
    x1: i32,
    y: i32,
    col: (u32, u32, u32, u32),
) {
    if y < 0 || y >= buf_h {
        return;
    }
    let row = (y * buf_w) as usize;
    for x in x0.max(0)..x1.min(buf_w) {
        blend_pixel(&mut px[row + x as usize], col.0, col.1, col.2, col.3);
    }
}

fn draw_vline(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x: i32,
    y0: i32,
    y1: i32,
    col: (u32, u32, u32, u32),
) {
    if x < 0 || x >= buf_w {
        return;
    }
    for y in y0.max(0)..y1.min(buf_h) {
        blend_pixel(
            &mut px[(y * buf_w + x) as usize],
            col.0,
            col.1,
            col.2,
            col.3,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_aa_line(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    thickness: f64,
    col: (u32, u32, u32, u32),
) {
    let half = thickness * 0.5;
    let min_x = (x0.min(x1) - half - 2.0).floor().max(0.0) as i32;
    let max_x = (x0.max(x1) + half + 2.0).ceil().min(buf_w as f64) as i32;
    let min_y = (y0.min(y1) - half - 2.0).floor().max(0.0) as i32;
    let max_y = (y0.max(y1) + half + 2.0).ceil().min(buf_h as f64) as i32;

    let vx = x1 - x0;
    let vy = y1 - y0;
    let len_sq = vx * vx + vy * vy;
    if len_sq < 1e-6 {
        return;
    }

    for py in min_y..max_y {
        let fy = py as f64 + 0.5;
        let row = (py * buf_w) as usize;
        for px_i in min_x..max_x {
            let fx = px_i as f64 + 0.5;
            let t = (((fx - x0) * vx + (fy - y0) * vy) / len_sq).clamp(0.0, 1.0);
            let cx = x0 + t * vx;
            let cy = y0 + t * vy;
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = ((col.3 as f64) * cov) as u32;
                blend_pixel(&mut px[row + px_i as usize], col.0, col.1, col.2, a);
            }
        }
    }
}

/// Crisp fallback vector matching Windows 11's monochrome USB plug + green checkmark badge
/// (used only if `IconSnapshot` was unavailable).
fn draw_native_usb_plug_icon(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    cx: i32,
    cy: i32,
    scale: f64,
    rgb: (u32, u32, u32),
) {
    let col = (rgb.0, rgb.1, rgb.2, 235u32);
    let fcx = cx as f64;
    let fcy = cy as f64;
    let thick = (1.5 * scale).max(1.2);
    // Main USB stem + arrow tip
    draw_aa_line(px, buf_w, buf_h, fcx, fcy + 7.0 * scale, fcx, fcy - 6.5 * scale, thick, col);
    draw_aa_line(px, buf_w, buf_h, fcx - 2.6 * scale, fcy - 3.5 * scale, fcx, fcy - 7.0 * scale, thick, col);
    draw_aa_line(px, buf_w, buf_h, fcx + 2.6 * scale, fcy - 3.5 * scale, fcx, fcy - 7.0 * scale, thick, col);
    // Left branch + circle node
    draw_aa_line(px, buf_w, buf_h, fcx, fcy + 2.5 * scale, fcx - 4.2 * scale, fcy - 1.5 * scale, thick, col);
    // Right branch + square node
    draw_aa_line(px, buf_w, buf_h, fcx, fcy + 0.5 * scale, fcx + 4.2 * scale, fcy - 3.0 * scale, thick, col);
    let dot_r = (2.4 * scale).round().max(2.0) as i32;
    draw_rounded_rect(
        px,
        buf_w,
        buf_h,
        cx - dot_r,
        cy + (5.0 * scale).round() as i32 - dot_r,
        dot_r * 2,
        dot_r * 2,
        dot_r as f64,
        col,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_speaker_icon(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    cx: i32,
    cy: i32,
    scale: f64,
    volume: f32,
    muted: bool,
    rgb: (u32, u32, u32),
) {
    let col = (rgb.0, rgb.1, rgb.2, 230u32);
    let fcx = cx as f64;
    let fcy = cy as f64;
    let bx = (fcx - 6.5 * scale).round() as i32;
    let bw = (4.0 * scale).round() as i32;
    let bh = (6.0 * scale).round() as i32;
    draw_rounded_rect(
        px,
        buf_w,
        buf_h,
        bx,
        cy - bh / 2,
        bw,
        bh,
        1.2 * scale,
        col,
        None,
    );
    let thick = (1.6 * scale).max(1.2);
    draw_aa_line(
        px,
        buf_w,
        buf_h,
        fcx - 3.5 * scale,
        fcy - 2.5 * scale,
        fcx + 0.5 * scale,
        fcy - 6.0 * scale,
        thick,
        col,
    );
    draw_aa_line(
        px,
        buf_w,
        buf_h,
        fcx - 3.5 * scale,
        fcy + 2.5 * scale,
        fcx + 0.5 * scale,
        fcy + 6.0 * scale,
        thick,
        col,
    );
    draw_aa_line(
        px,
        buf_w,
        buf_h,
        fcx + 0.5 * scale,
        fcy - 6.0 * scale,
        fcx + 0.5 * scale,
        fcy + 6.0 * scale,
        thick,
        col,
    );

    if muted || volume <= 0.005 {
        let mcol = (248u32, 113u32, 113u32, 240u32);
        draw_aa_line(
            px,
            buf_w,
            buf_h,
            fcx + 3.0 * scale,
            fcy - 3.2 * scale,
            fcx + 7.5 * scale,
            fcy + 3.2 * scale,
            thick,
            mcol,
        );
        draw_aa_line(
            px,
            buf_w,
            buf_h,
            fcx + 7.5 * scale,
            fcy - 3.2 * scale,
            fcx + 3.0 * scale,
            fcy + 3.2 * scale,
            thick,
            mcol,
        );
    } else {
        draw_aa_line(
            px,
            buf_w,
            buf_h,
            fcx + 3.2 * scale,
            fcy - 2.8 * scale,
            fcx + 4.4 * scale,
            fcy,
            (1.4 * scale).max(1.1),
            col,
        );
        draw_aa_line(
            px,
            buf_w,
            buf_h,
            fcx + 4.4 * scale,
            fcy,
            fcx + 3.2 * scale,
            fcy + 2.8 * scale,
            (1.4 * scale).max(1.1),
            col,
        );
        if volume > 0.45 {
            draw_aa_line(
                px,
                buf_w,
                buf_h,
                fcx + 5.8 * scale,
                fcy - 5.0 * scale,
                fcx + 7.4 * scale,
                fcy,
                (1.4 * scale).max(1.1),
                col,
            );
            draw_aa_line(
                px,
                buf_w,
                buf_h,
                fcx + 7.4 * scale,
                fcy,
                fcx + 5.8 * scale,
                fcy + 5.0 * scale,
                (1.4 * scale).max(1.1),
                col,
            );
        }
    }
}

fn draw_sun_icon(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    cx: i32,
    cy: i32,
    scale: f64,
    rgb: (u32, u32, u32),
) {
    let col = (rgb.0, rgb.1, rgb.2, 230u32);
    let r = (3.5 * scale).round() as i32;
    draw_rounded_rect(
        px,
        buf_w,
        buf_h,
        cx - r,
        cy - r,
        r * 2,
        r * 2,
        r as f64,
        col,
        None,
    );
    let fcx = cx as f64;
    let fcy = cy as f64;
    let r_in = 5.2 * scale;
    let r_out = 7.4 * scale;
    let thick = (1.35 * scale).max(1.0);
    for k in 0..8 {
        let ang = (k as f64) * std::f64::consts::FRAC_PI_4;
        let (s, c) = ang.sin_cos();
        draw_aa_line(
            px,
            buf_w,
            buf_h,
            fcx + c * r_in,
            fcy + s * r_in,
            fcx + c * r_out,
            fcy + s * r_out,
            thick,
            col,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_battery_icon(
    px: &mut [u32],
    buf_w: i32,
    buf_h: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    percent: u8,
    charging: bool,
    light_theme: bool,
    scale: f64,
) {
    let outline = if light_theme {
        (30u32, 41u32, 59u32, 220u32)
    } else {
        (240u32, 244u32, 250u32, 225u32)
    };
    let fill_col = if charging {
        (52u32, 211u32, 153u32, 240u32)
    } else if percent <= 20 {
        (248u32, 113u32, 113u32, 240u32)
    } else if light_theme {
        (30u32, 41u32, 59u32, 230u32)
    } else {
        (240u32, 244u32, 250u32, 235u32)
    };

    draw_rounded_rect(
        px,
        buf_w,
        buf_h,
        x,
        y,
        w,
        h,
        3.0 * scale,
        (0, 0, 0, 0),
        Some(outline),
    );
    let nub_w = (2.5 * scale).round().max(2.0) as i32;
    let nub_h = (h as f64 * 0.45).round().max(4.0) as i32;
    draw_rounded_rect(
        px,
        buf_w,
        buf_h,
        x + w + (1.0 * scale).round() as i32,
        y + (h - nub_h) / 2,
        nub_w,
        nub_h,
        1.2 * scale,
        outline,
        None,
    );

    let pad = (2.2 * scale).round().max(2.0) as i32;
    let inner_w = (w - pad * 2).max(2);
    let inner_h = (h - pad * 2).max(2);
    let fill_w = ((inner_w as f64) * (percent.min(100) as f64 / 100.0)).round() as i32;
    if fill_w > 0 {
        draw_rounded_rect(
            px,
            buf_w,
            buf_h,
            x + pad,
            y + pad,
            fill_w.max(2),
            inner_h,
            1.4 * scale,
            fill_col,
            None,
        );
    }
}
