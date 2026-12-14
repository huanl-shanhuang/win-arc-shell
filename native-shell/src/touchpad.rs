use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidP_GetButtonCaps, HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages, HidP_GetValueCaps,
    HidP_Input, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_VALUE_TYPE,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
    HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RIDI_DEVICEINFO, RIDI_PREPARSEDDATA, RID_DEVICE_INFO, RID_INPUT, RIM_TYPEHID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SendNotifyMessageW,
    HWND_BROADCAST, WM_INPUT, WM_SETTINGCHANGE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_X: u16 = 0x30;
const HID_USAGE_GENERIC_Y: u16 = 0x31;

const HID_USAGE_PAGE_DIGITIZER: u16 = 0x0D;
const HID_USAGE_DIGITIZER_TOUCH_PAD: u16 = 0x05;
const HID_USAGE_DIGITIZER_TIP_SWITCH: u16 = 0x42;
const HID_USAGE_DIGITIZER_CONTACT_ID: u16 = 0x51;
const HID_USAGE_DIGITIZER_CONTACT_COUNT: u16 = 0x54;

static THREE_FINGER_UP_PENDING: AtomicBool = AtomicBool::new(false);
static THREE_FINGER_DOWN_PENDING: AtomicBool = AtomicBool::new(false);
static GESTURE_STATE: OnceLock<Mutex<TouchpadTracker>> = OnceLock::new();

thread_local! {
    static RAW_INPUT_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(256));
}

fn tracker() -> &'static Mutex<TouchpadTracker> {
    GESTURE_STATE.get_or_init(|| Mutex::new(TouchpadTracker::new()))
}

#[derive(Clone, Debug)]
struct AxisCap {
    link_collection: u16,
    logical_min: i32,
    logical_max: i32,
}

#[derive(Clone, Debug)]
struct ContactSlotCaps {
    link_collection: u16,
    has_tip_switch: bool,
    has_contact_id: bool,
    x: Option<AxisCap>,
    y: Option<AxisCap>,
}

struct DeviceParser {
    preparsed: Vec<u8>,
    contact_count_collection: Option<u16>,
    slots: Vec<ContactSlotCaps>,
}

impl DeviceParser {
    unsafe fn from_device(h_device: HANDLE) -> Option<Self> {
        let mut pdata_size: u32 = 0;
        GetRawInputDeviceInfoW(h_device, RIDI_PREPARSEDDATA, None, &mut pdata_size);
        if pdata_size == 0 {
            return None;
        }
        let mut preparsed = vec![0u8; pdata_size as usize];
        if GetRawInputDeviceInfoW(
            h_device,
            RIDI_PREPARSEDDATA,
            Some(preparsed.as_mut_ptr() as *mut c_void),
            &mut pdata_size,
        ) == u32::MAX
        {
            return None;
        }

        let ppd = PHIDP_PREPARSED_DATA(preparsed.as_mut_ptr() as isize);
        let mut caps = HIDP_CAPS::default();
        if HidP_GetCaps(ppd, &mut caps) != HIDP_STATUS_SUCCESS {
            return None;
        }

        let mut contact_count_collection: Option<u16> = None;
        let mut slot_map: HashMap<u16, ContactSlotCaps> = HashMap::new();

        if caps.NumberInputValueCaps > 0 {
            let mut val_len = caps.NumberInputValueCaps;
            let mut val_caps = vec![HIDP_VALUE_CAPS::default(); val_len as usize];
            if HidP_GetValueCaps(HidP_Input, val_caps.as_mut_ptr(), &mut val_len, ppd)
                == HIDP_STATUS_SUCCESS
            {
                for vc in val_caps.iter().take(val_len as usize) {
                    if vc.IsRange.as_bool() {
                        continue;
                    }
                    let usage = vc.Anonymous.NotRange.Usage;
                    let lc = vc.LinkCollection;
                    if vc.UsagePage == HID_USAGE_PAGE_DIGITIZER
                        && usage == HID_USAGE_DIGITIZER_CONTACT_COUNT
                    {
                        contact_count_collection = Some(lc);
                    } else if vc.UsagePage == HID_USAGE_PAGE_DIGITIZER
                        && usage == HID_USAGE_DIGITIZER_CONTACT_ID
                    {
                        let slot = slot_map.entry(lc).or_insert_with(|| ContactSlotCaps {
                            link_collection: lc,
                            has_tip_switch: false,
                            has_contact_id: false,
                            x: None,
                            y: None,
                        });
                        slot.has_contact_id = true;
                    } else if vc.UsagePage == HID_USAGE_PAGE_GENERIC
                        && (usage == HID_USAGE_GENERIC_X || usage == HID_USAGE_GENERIC_Y)
                    {
                        let lmin = vc.LogicalMin;
                        let lmax = if vc.LogicalMax > vc.LogicalMin {
                            vc.LogicalMax
                        } else {
                            vc.LogicalMin + 1000
                        };
                        let axis = AxisCap {
                            link_collection: lc,
                            logical_min: lmin,
                            logical_max: lmax,
                        };
                        let slot = slot_map.entry(lc).or_insert_with(|| ContactSlotCaps {
                            link_collection: lc,
                            has_tip_switch: false,
                            has_contact_id: false,
                            x: None,
                            y: None,
                        });
                        if usage == HID_USAGE_GENERIC_X {
                            slot.x = Some(axis);
                        } else {
                            slot.y = Some(axis);
                        }
                    }
                }
            }
        }

        if caps.NumberInputButtonCaps > 0 {
            let mut btn_len = caps.NumberInputButtonCaps;
            let mut btn_caps = vec![HIDP_BUTTON_CAPS::default(); btn_len as usize];
            if HidP_GetButtonCaps(HidP_Input, btn_caps.as_mut_ptr(), &mut btn_len, ppd)
                == HIDP_STATUS_SUCCESS
            {
                for bc in btn_caps.iter().take(btn_len as usize) {
                    if bc.IsRange.as_bool() {
                        continue;
                    }
                    if bc.UsagePage == HID_USAGE_PAGE_DIGITIZER
                        && bc.Anonymous.NotRange.Usage == HID_USAGE_DIGITIZER_TIP_SWITCH
                    {
                        let lc = bc.LinkCollection;
                        let slot = slot_map.entry(lc).or_insert_with(|| ContactSlotCaps {
                            link_collection: lc,
                            has_tip_switch: false,
                            has_contact_id: false,
                            x: None,
                            y: None,
                        });
                        slot.has_tip_switch = true;
                    }
                }
            }
        }

        let mut slots: Vec<ContactSlotCaps> = slot_map
            .into_values()
            .filter(|s| s.x.is_some() && s.y.is_some() && (s.has_tip_switch || s.has_contact_id))
            .collect();
        slots.sort_by_key(|s| s.link_collection);

        if slots.is_empty() {
            return None;
        }

        Some(Self {
            preparsed,
            contact_count_collection,
            slots,
        })
    }

    unsafe fn parse_down_contacts(
        &mut self,
        report: &mut [u8],
        out: &mut [(u32, f32, f32); 8],
    ) -> (Option<u32>, usize) {
        let ppd = PHIDP_PREPARSED_DATA(self.preparsed.as_mut_ptr() as isize);

        let contact_count = self.contact_count_collection.and_then(|lc| {
            let mut val: u32 = 0;
            if HidP_GetUsageValue(
                HidP_Input,
                HID_USAGE_PAGE_DIGITIZER,
                lc,
                HID_USAGE_DIGITIZER_CONTACT_COUNT,
                &mut val,
                ppd,
                report,
            ) == HIDP_STATUS_SUCCESS
            {
                Some(val)
            } else {
                None
            }
        });

        let mut out_len = 0usize;
        for (idx, slot) in self.slots.iter().enumerate() {
            if out_len >= 8 {
                break;
            }
            if slot.has_tip_switch {
                let mut usages = [0u16; 8];
                let mut count = usages.len() as u32;
                let st = HidP_GetUsages(
                    HidP_Input,
                    HID_USAGE_PAGE_DIGITIZER,
                    slot.link_collection,
                    usages.as_mut_ptr(),
                    &mut count,
                    ppd,
                    report,
                );
                let down = st == HIDP_STATUS_SUCCESS
                    && usages[..count as usize]
                        .iter()
                        .any(|&u| u == HID_USAGE_DIGITIZER_TIP_SWITCH);
                if !down {
                    continue;
                }
            }

            let cid = if slot.has_contact_id {
                let mut val: u32 = 0;
                if HidP_GetUsageValue(
                    HidP_Input,
                    HID_USAGE_PAGE_DIGITIZER,
                    slot.link_collection,
                    HID_USAGE_DIGITIZER_CONTACT_ID,
                    &mut val,
                    ppd,
                    report,
                ) == HIDP_STATUS_SUCCESS
                {
                    val
                } else {
                    idx as u32
                }
            } else {
                idx as u32
            };

            let (Some(x_cap), Some(y_cap)) = (&slot.x, &slot.y) else {
                continue;
            };
            let mut raw_x: u32 = 0;
            let mut raw_y: u32 = 0;
            let ok_x = HidP_GetUsageValue(
                HidP_Input,
                HID_USAGE_PAGE_GENERIC,
                x_cap.link_collection,
                HID_USAGE_GENERIC_X,
                &mut raw_x,
                ppd,
                report,
            ) == HIDP_STATUS_SUCCESS;
            let ok_y = HidP_GetUsageValue(
                HidP_Input,
                HID_USAGE_PAGE_GENERIC,
                y_cap.link_collection,
                HID_USAGE_GENERIC_Y,
                &mut raw_y,
                ppd,
                report,
            ) == HIDP_STATUS_SUCCESS;

            if ok_x && ok_y {
                let nx = ((raw_x as i32 - x_cap.logical_min) as f32)
                    / ((x_cap.logical_max - x_cap.logical_min).max(1) as f32);
                let ny = ((raw_y as i32 - y_cap.logical_min) as f32)
                    / ((y_cap.logical_max - y_cap.logical_min).max(1) as f32);
                out[out_len] = (cid, nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0));
                out_len += 1;
            }
        }

        (contact_count, out_len)
    }
}

struct TouchpadTracker {
    devices: HashMap<isize, Option<DeviceParser>>,
    active: [(u32, f32, f32); 8],
    active_len: usize,
    pending: [(u32, f32, f32); 8],
    pending_len: usize,
    expected_count: usize,
    three_finger_anchor: Option<(f32, f32)>,
    non_three_since: Option<Instant>,
    triggered_this_touch: bool,
    last_packet: Instant,
}

impl TouchpadTracker {
    fn new() -> Self {
        Self {
            devices: HashMap::new(),
            active: [(0, 0.0, 0.0); 8],
            active_len: 0,
            pending: [(0, 0.0, 0.0); 8],
            pending_len: 0,
            expected_count: 0,
            three_finger_anchor: None,
            non_three_since: None,
            triggered_this_touch: false,
            last_packet: Instant::now(),
        }
    }

    fn reset_touch(&mut self) {
        self.active_len = 0;
        self.pending_len = 0;
        self.expected_count = 0;
        self.three_finger_anchor = None;
        self.non_three_since = None;
        self.triggered_this_touch = false;
    }

    unsafe fn process_hid(&mut self, h_device: HANDLE, report: &mut [u8]) {
        let now = Instant::now();
        if now.duration_since(self.last_packet).as_millis() > 240 {
            self.reset_touch();
        }
        self.last_packet = now;

        let key = h_device.0 as isize;
        let parser_opt = self
            .devices
            .entry(key)
            .or_insert_with(|| DeviceParser::from_device(h_device));
        let Some(parser) = parser_opt.as_mut() else {
            return;
        };

        let slot_capacity = parser.slots.len();
        let mut frame = [(0u32, 0.0f32, 0.0f32); 8];
        let (contact_count_opt, frame_len) = parser.parse_down_contacts(report, &mut frame);

        match contact_count_opt {
            Some(c) if c > 0 => {
                let total_reported = c as usize;
                if total_reported <= slot_capacity {
                    self.pending_len = 0;
                    self.expected_count = 0;
                    self.active[..frame_len].copy_from_slice(&frame[..frame_len]);
                    self.active_len = frame_len;
                } else {
                    self.pending_len = 0;
                    self.expected_count = total_reported;
                    let take = frame_len.min(8);
                    self.pending[..take].copy_from_slice(&frame[..take]);
                    self.pending_len = take;
                    if self.pending_len >= self.expected_count {
                        self.active[..self.pending_len]
                            .copy_from_slice(&self.pending[..self.pending_len]);
                        self.active_len = self.pending_len;
                        self.pending_len = 0;
                        self.expected_count = 0;
                    } else {
                        return;
                    }
                }
            }
            Some(0) if self.expected_count > 0 => {
                for &c in &frame[..frame_len] {
                    if self.pending_len < 8 {
                        self.pending[self.pending_len] = c;
                        self.pending_len += 1;
                    }
                }
                if self.pending_len >= self.expected_count || frame_len == 0 {
                    self.active[..self.pending_len]
                        .copy_from_slice(&self.pending[..self.pending_len]);
                    self.active_len = self.pending_len;
                    self.pending_len = 0;
                    self.expected_count = 0;
                } else {
                    return;
                }
            }
            _ => {
                self.pending_len = 0;
                self.expected_count = 0;
                self.active[..frame_len].copy_from_slice(&frame[..frame_len]);
                self.active_len = frame_len;
            }
        }

        if self.active_len == 0 {
            self.reset_touch();
            return;
        }

        if self.active_len == 3 {
            self.non_three_since = None;
            let mut sum_x = 0.0f32;
            let mut sum_y = 0.0f32;
            for &(_, x, y) in &self.active[..3] {
                sum_x += x;
                sum_y += y;
            }
            let cx = sum_x / 3.0;
            let cy = sum_y / 3.0;

            match self.three_finger_anchor {
                None => self.three_finger_anchor = Some((cx, cy)),
                Some((ax, ay)) if !self.triggered_this_touch => {
                    let dx = cx - ax;
                    let dy = cy - ay;
                    let up_dist = -dy;
                    let down_dist = dy;
                    if up_dist >= 0.055 && up_dist > dx.abs() * 1.10 {
                        self.triggered_this_touch = true;
                        THREE_FINGER_UP_PENDING.store(true, Ordering::SeqCst);
                    } else if down_dist >= 0.055 && down_dist > dx.abs() * 1.10 {
                        self.triggered_this_touch = true;
                        THREE_FINGER_DOWN_PENDING.store(true, Ordering::SeqCst);
                    }
                }
                _ => {}
            }
        } else {
            // Brief 1-2 frame finger jitter (<70ms) keeps anchor alive so fast swipes stay responsive.
            let expired = match self.non_three_since {
                None => {
                    self.non_three_since = Some(now);
                    false
                }
                Some(t0) => now.duration_since(t0).as_millis() >= 70,
            };
            if expired {
                self.three_finger_anchor = None;
            }
        }
    }
}

/// Manages Precision Touchpad Raw Input capture and temporarily disables the built-in
/// Windows three-finger slide gesture while our Stage Manager is active, restoring it on drop.
pub struct TouchpadGestureHost {
    hwnd: HWND,
    prev_three_finger_slide: Option<u32>,
    modified_registry: bool,
}

const PTP_REG_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad");
const PTP_THREE_FINGER_SLIDE: PCWSTR = w!("ThreeFingerSlideEnabled");

impl TouchpadGestureHost {
    pub fn install() -> Self {
        let (prev_three_finger_slide, modified_registry) =
            Self::suppress_system_three_finger_slide();
        let hwnd = unsafe { Self::create_raw_input_window() };
        if !hwnd.is_invalid() {
            unsafe {
                let rid = [RAWINPUTDEVICE {
                    usUsagePage: HID_USAGE_PAGE_DIGITIZER,
                    usUsage: HID_USAGE_DIGITIZER_TOUCH_PAD,
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                }];
                let _ = RegisterRawInputDevices(&rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            }
        }

        Self {
            hwnd,
            prev_three_finger_slide,
            modified_registry,
        }
    }

    pub fn take_three_finger_up_request(&self) -> bool {
        THREE_FINGER_UP_PENDING.swap(false, Ordering::SeqCst)
    }

    pub fn take_three_finger_down_request(&self) -> bool {
        THREE_FINGER_DOWN_PENDING.swap(false, Ordering::SeqCst)
    }

    unsafe fn create_raw_input_window() -> HWND {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let cls_name = w!("WinNativeShellTouchpadRawInput");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(touchpad_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: cls_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name,
            w!(""),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            hinstance,
            None,
        )
        .unwrap_or(HWND(std::ptr::null_mut()))
    }

    fn suppress_system_three_finger_slide() -> (Option<u32>, bool) {
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PTP_REG_SUBKEY,
                0,
                KEY_READ | KEY_WRITE,
                &mut hkey,
            )
            .is_err()
            {
                return (None, false);
            }

            let mut val_type = REG_VALUE_TYPE::default();
            let mut data: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            let query_ok = RegQueryValueExW(
                hkey,
                PTP_THREE_FINGER_SLIDE,
                None,
                Some(&mut val_type),
                Some(&mut data as *mut u32 as *mut u8),
                Some(&mut size),
            )
            .is_ok()
                && val_type == REG_DWORD;

            let prev = if query_ok { Some(data) } else { None };
            let mut changed = false;
            if prev != Some(0) {
                let zero: u32 = 0;
                let bytes = std::slice::from_raw_parts(&zero as *const u32 as *const u8, 4);
                if RegSetValueExW(hkey, PTP_THREE_FINGER_SLIDE, 0, REG_DWORD, Some(bytes)).is_ok() {
                    changed = true;
                    let _ = SendNotifyMessageW(
                        HWND_BROADCAST,
                        WM_SETTINGCHANGE,
                        WPARAM(0),
                        LPARAM(PTP_REG_SUBKEY.as_ptr() as isize),
                    );
                }
            }
            let _ = RegCloseKey(hkey);
            (prev, changed)
        }
    }

    fn restore_system_three_finger_slide(&self) {
        if !self.modified_registry {
            return;
        }
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PTP_REG_SUBKEY,
                0,
                KEY_WRITE,
                &mut hkey,
            )
            .is_ok()
            {
                match self.prev_three_finger_slide {
                    Some(v) => {
                        let bytes =
                            std::slice::from_raw_parts(&v as *const u32 as *const u8, 4);
                        let _ =
                            RegSetValueExW(hkey, PTP_THREE_FINGER_SLIDE, 0, REG_DWORD, Some(bytes));
                    }
                    None => {
                        let _ = RegDeleteValueW(hkey, PTP_THREE_FINGER_SLIDE);
                    }
                }
                let _ = RegCloseKey(hkey);
                let _ = SendNotifyMessageW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    LPARAM(PTP_REG_SUBKEY.as_ptr() as isize),
                );
            }
        }
    }
}

impl Drop for TouchpadGestureHost {
    fn drop(&mut self) {
        self.restore_system_three_finger_slide();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn touchpad_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_INPUT {
        let hraw = HRAWINPUT(lparam.0 as *mut c_void);
        let mut size: u32 = 0;
        let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_size);
        if size > 0 {
            RAW_INPUT_BUF.with(|cell| {
                let mut buf = cell.borrow_mut();
                if buf.len() < size as usize {
                    buf.resize(size as usize, 0);
                }
                let written = GetRawInputData(
                    hraw,
                    RID_INPUT,
                    Some(buf.as_mut_ptr() as *mut c_void),
                    &mut size,
                    hdr_size,
                );
                if written != u32::MAX && (written as usize) >= std::mem::size_of::<RAWINPUTHEADER>()
                {
                    let raw = &*(buf.as_ptr() as *const RAWINPUT);
                    if raw.header.dwType == RIM_TYPEHID.0 {
                        let h_device = raw.header.hDevice;
                        let hid = &raw.data.hid;
                        let count = hid.dwCount as usize;
                        let stride = hid.dwSizeHid as usize;
                        let base_offset = std::mem::offset_of!(RAWINPUT, data)
                            + std::mem::offset_of!(windows::Win32::UI::Input::RAWHID, bRawData);
                        if count > 0 && stride > 0 && base_offset < written as usize {
                            let available = (written as usize) - base_offset;
                            if let Ok(mut tr) = tracker().lock() {
                                for i in 0..count {
                                    let start = i * stride;
                                    let end = start + stride;
                                    if end <= available {
                                        let report = &mut buf[base_offset + start..base_offset + end];
                                        tr.process_hid(h_device, report);
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
        return LRESULT(0);
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn probe_touchpad_devices() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    unsafe {
        let mut count: u32 = 0;
        let elem_size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        let _ = GetRawInputDeviceList(None, &mut count, elem_size);
        let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
        let got = GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, elem_size);
        if got == u32::MAX {
            return "GetRawInputDeviceList failed".to_string();
        }
        let _ = writeln!(out, "Total raw input devices: {}", got);
        for item in list.iter().take(got as usize) {
            if item.dwType != RIM_TYPEHID {
                continue;
            }
            let mut info = RID_DEVICE_INFO::default();
            info.cbSize = std::mem::size_of::<RID_DEVICE_INFO>() as u32;
            let mut info_size = info.cbSize;
            if GetRawInputDeviceInfoW(
                item.hDevice,
                RIDI_DEVICEINFO,
                Some(&mut info as *mut _ as *mut c_void),
                &mut info_size,
            ) == u32::MAX
            {
                continue;
            }
            let hid_info = info.Anonymous.hid;
            if hid_info.usUsagePage != HID_USAGE_PAGE_DIGITIZER {
                continue;
            }
            let _ = writeln!(
                out,
                "HID dev={:?} VID={:#06x} PID={:#06x} UsagePage={:#04x} Usage={:#04x}",
                item.hDevice.0,
                hid_info.dwVendorId,
                hid_info.dwProductId,
                hid_info.usUsagePage,
                hid_info.usUsage
            );
        }
    }
    out
}
