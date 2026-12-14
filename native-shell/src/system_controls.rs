use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI16, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::core::{w, BSTR, VARIANT};
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::NetworkManagement::WiFi::{
    wlan_intf_opcode_current_connection, WlanCloseHandle, WlanDisconnect,
    WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList, WlanOpenHandle,
    WlanQueryInterface, WlanScan, WLAN_AVAILABLE_NETWORK_CONNECTED,
    WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoSetProxyBlanket,
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
    EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_AUTHN_LEVEL_DEFAULT,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_LWIN,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;

#[derive(Clone, Debug)]
pub struct BatteryInfo {
    pub has_battery: bool,
    pub percent: u8,
    pub charging: bool,
}

pub fn get_battery_info() -> BatteryInfo {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut status).is_ok() {
            let has_battery = status.BatteryFlag != 128 && status.BatteryFlag != 255;
            let percent = if status.BatteryLifePercent <= 100 {
                status.BatteryLifePercent
            } else {
                100
            };
            let charging = status.ACLineStatus == 1;
            return BatteryInfo {
                has_battery,
                percent,
                charging,
            };
        }
    }
    BatteryInfo {
        has_battery: false,
        percent: 100,
        charging: true,
    }
}

// ============================================================================
// 1. Persistent Core Audio Controller (< 0.05ms per call, 100% native sync)
// ============================================================================

pub struct AudioController {
    endpoint: Option<IAudioEndpointVolume>,
}

impl AudioController {
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut ctrl = Self { endpoint: None };
        ctrl.reconnect();
        ctrl
    }

    fn reconnect(&mut self) {
        unsafe {
            let enumerator: Result<IMMDeviceEnumerator, _> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
            if let Ok(en) = enumerator {
                if let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eConsole) {
                    if let Ok(ep) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        self.endpoint = Some(ep);
                        return;
                    }
                }
            }
            self.endpoint = None;
        }
    }

    pub fn get_volume(&mut self) -> (f32, bool) {
        for _ in 0..2 {
            if let Some(ep) = &self.endpoint {
                unsafe {
                    if let (Ok(lvl), Ok(muted)) =
                        (ep.GetMasterVolumeLevelScalar(), ep.GetMute())
                    {
                        return (lvl, muted.as_bool());
                    }
                }
            }
            self.reconnect();
        }
        (0.5, false)
    }

    pub fn set_volume(&mut self, level: f32) {
        let clamped = level.clamp(0.0, 1.0);
        for _ in 0..2 {
            if let Some(ep) = &self.endpoint {
                unsafe {
                    if clamped > 0.01 {
                        if let Ok(m) = ep.GetMute() {
                            if m.as_bool() {
                                let _ = ep.SetMute(false, std::ptr::null());
                            }
                        }
                    }
                    if ep.SetMasterVolumeLevelScalar(clamped, std::ptr::null()).is_ok() {
                        return;
                    }
                }
            }
            self.reconnect();
        }
    }

    pub fn toggle_mute(&mut self) -> bool {
        for _ in 0..2 {
            if let Some(ep) = &self.endpoint {
                unsafe {
                    if let Ok(muted) = ep.GetMute() {
                        let next = !muted.as_bool();
                        if ep.SetMute(next, std::ptr::null()).is_ok() {
                            return next;
                        }
                    }
                }
            }
            self.reconnect();
        }
        false
    }
}

// ============================================================================
// 2. Persistent Native COM WMI Brightness Actor (~1ms, 60fps smooth, zero ps)
// ============================================================================

struct BrightnessShared {
    current: AtomicU8,
    pending_target: AtomicI16, // -1 = none, 0..=100 = target
    notify_lock: Mutex<()>,
    notify_cv: Condvar,
}

pub struct BrightnessController {
    shared: Arc<BrightnessShared>,
}

impl BrightnessController {
    pub fn new() -> Self {
        let shared = Arc::new(BrightnessShared {
            current: AtomicU8::new(50),
            pending_target: AtomicI16::new(-1),
            notify_lock: Mutex::new(()),
            notify_cv: Condvar::new(),
        });

        let bg = Arc::clone(&shared);
        std::thread::spawn(move || brightness_worker_loop(bg));

        Self { shared }
    }

    /// Instant non-blocking read (0ms) of the live Windows brightness (0..=100).
    pub fn get(&self) -> u8 {
        self.shared.current.load(Ordering::Relaxed)
    }

    /// Instant non-blocking write (0ms on UI thread); coalesces rapid drags and applies via COM WMI in ~1ms.
    pub fn set(&self, percent: u8) {
        let p = percent.min(100);
        self.shared.current.store(p, Ordering::Relaxed);
        self.shared.pending_target.store(p as i16, Ordering::Release);
        let _guard = self.shared.notify_lock.lock();
        self.shared.notify_cv.notify_one();
    }
}

fn brightness_worker_loop(shared: Arc<BrightnessShared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );

        let Ok(services) = connect_wmi_root() else {
            return;
        };

        let mut method_relpath = query_methods_relpath(&services).unwrap_or_default();
        if let Some(b) = query_brightness(&services) {
            shared.current.store(b, Ordering::Relaxed);
        }

        // Prepare reusable WmiSetBrightness method input template
        let method_class_res = get_wmi_method_template(&services);

        loop {
            // Drain any pending target immediately (coalesced to latest value)
            let target = shared.pending_target.swap(-1, Ordering::AcqRel);
            if target >= 0 {
                if method_relpath.is_empty() {
                    if let Some(rp) = query_methods_relpath(&services) {
                        method_relpath = rp;
                    }
                }
                if !method_relpath.is_empty() {
                    if let Ok(ref in_def) = method_class_res {
                        let _ = exec_wmi_set_brightness(
                            &services,
                            in_def,
                            &method_relpath,
                            target as u8,
                        );
                    }
                }
                continue;
            }

            // Wait up to 250ms for next slider drag, then sync external brightness (Fn keys / Win Quick Settings)
            let guard = shared.notify_lock.lock().unwrap();
            let _ = shared
                .notify_cv
                .wait_timeout(guard, Duration::from_millis(250));

            if shared.pending_target.load(Ordering::Acquire) < 0 {
                if let Some(b) = query_brightness(&services) {
                    shared.current.store(b, Ordering::Relaxed);
                }
            }
        }
    }
}

unsafe fn connect_wmi_root() -> windows::core::Result<IWbemServices> {
    let locator: IWbemLocator =
        CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
    let services = locator.ConnectServer(
        &BSTR::from("ROOT\\WMI"),
        &BSTR::new(),
        &BSTR::new(),
        &BSTR::new(),
        0,
        &BSTR::new(),
        None,
    )?;
    let _ = CoSetProxyBlanket(
        &services,
        RPC_C_AUTHN_WINNT,
        RPC_C_AUTHZ_NONE,
        None,
        RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_IMP_LEVEL_IMPERSONATE,
        None,
        EOAC_NONE,
    );
    Ok(services)
}

unsafe fn query_brightness(services: &IWbemServices) -> Option<u8> {
    let enumerator = services
        .ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from("SELECT CurrentBrightness FROM WmiMonitorBrightness"),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
        .ok()?;
    let mut objs = [None; 1];
    let mut returned = 0u32;
    let _ = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned).ok();
    if returned == 0 {
        return None;
    }
    let obj = objs[0].as_ref()?;
    let mut b_var = VARIANT::default();
    obj.Get(w!("CurrentBrightness"), 0, &mut b_var, None, None).ok()?;
    let brightness = b_var
        .to_string()
        .trim()
        .parse::<u8>()
        .or_else(|_| i32::try_from(&b_var).map(|v| v.clamp(0, 100) as u8))
        .unwrap_or(50);
    Some(brightness)
}

unsafe fn query_methods_relpath(services: &IWbemServices) -> Option<String> {
    let enumerator = services
        .ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from("SELECT __RELPATH FROM WmiMonitorBrightnessMethods"),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
        .ok()?;
    let mut objs = [None; 1];
    let mut returned = 0u32;
    let _ = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned).ok();
    if returned == 0 {
        return None;
    }
    let obj = objs[0].as_ref()?;
    let mut p_var = VARIANT::default();
    obj.Get(w!("__RELPATH"), 0, &mut p_var, None, None).ok()?;
    let relpath = p_var.to_string();
    if relpath.is_empty() {
        None
    } else {
        Some(relpath)
    }
}

unsafe fn get_wmi_method_template(
    services: &IWbemServices,
) -> windows::core::Result<IWbemClassObject> {
    let mut class_obj: Option<IWbemClassObject> = None;
    services.GetObject(
        &BSTR::from("WmiMonitorBrightnessMethods"),
        Default::default(),
        None,
        Some(&mut class_obj),
        None,
    )?;
    let class_obj = class_obj.ok_or_else(windows::core::Error::from_win32)?;
    let mut in_def: Option<IWbemClassObject> = None;
    class_obj.GetMethod(
        w!("WmiSetBrightness"),
        0,
        &mut in_def,
        std::ptr::null_mut(),
    )?;
    in_def.ok_or_else(windows::core::Error::from_win32)
}

unsafe fn exec_wmi_set_brightness(
    services: &IWbemServices,
    in_def: &IWbemClassObject,
    relpath: &str,
    brightness: u8,
) -> windows::core::Result<()> {
    let in_params = in_def.SpawnInstance(0)?;
    // WMI COM Automation maps CIM_UINT32 -> VT_I4 (i32) and CIM_UINT8 -> VT_UI1 (u8)
    let v_timeout = VARIANT::from(1i32);
    let v_bright = VARIANT::from(brightness);
    in_params.Put(w!("Timeout"), 0, &v_timeout, 0)?;
    in_params.Put(w!("Brightness"), 0, &v_bright, 0)?;

    services.ExecMethod(
        &BSTR::from(relpath),
        &BSTR::from("WmiSetBrightness"),
        Default::default(),
        None,
        &in_params,
        None,
        None,
    )
}

/// Diagnostic self-test: verifies WMI brightness read + write on this machine.
pub fn test_brightness_wmi() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );
        match connect_wmi_root() {
            Ok(svc) => {
                let cur = query_brightness(&svc);
                let rp = query_methods_relpath(&svc);
                println!("WMI cur={cur:?}, relpath={rp:?}");
                if let (Some(c), Some(r)) = (cur, rp) {
                    match get_wmi_method_template(&svc) {
                        Ok(def) => {
                            let res = exec_wmi_set_brightness(&svc, &def, &r, c);
                            println!("WmiSetBrightness({c}) => {res:?}");
                        }
                        Err(e) => println!("get_wmi_method_template err: {e:?}"),
                    }
                }
            }
            Err(e) => println!("connect_wmi_root err: {e:?}"),
        }
    }
}

// ============================================================================
// 3. Native Win32 WLAN API Controller (< 2ms, zero netsh stalls on UI thread)
// ============================================================================

#[derive(Clone, Debug)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: String,
    pub connected: bool,
}

#[derive(Clone, Debug)]
pub struct WifiSnapshot {
    pub on: bool,
    pub ssid: String,
    pub networks: Vec<WifiNetwork>,
}

pub struct WifiController {
    snapshot: Arc<Mutex<WifiSnapshot>>,
    scan_flag: Arc<AtomicBool>,
}

impl WifiController {
    pub fn new() -> Self {
        let snapshot = Arc::new(Mutex::new(WifiSnapshot {
            on: true,
            ssid: "WLAN".to_string(),
            networks: Vec::new(),
        }));
        let scan_flag = Arc::new(AtomicBool::new(true));

        let bg_snap = Arc::clone(&snapshot);
        let bg_flag = Arc::clone(&scan_flag);
        std::thread::spawn(move || loop {
            let force_scan = bg_flag.swap(false, Ordering::AcqRel);
            let fresh = query_wlan_native(force_scan);
            if let Ok(mut guard) = bg_snap.lock() {
                *guard = fresh;
            }
            for _ in 0..30 {
                if bg_flag.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });

        Self {
            snapshot,
            scan_flag,
        }
    }

    /// Instant non-blocking read (0ms) of the latest Wi-Fi snapshot.
    pub fn snapshot(&self) -> WifiSnapshot {
        self.snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or(WifiSnapshot {
                on: true,
                ssid: "WLAN".to_string(),
                networks: Vec::new(),
            })
    }

    /// Request an immediate background refresh/scan without blocking the UI.
    pub fn trigger_refresh(&self) {
        self.scan_flag.store(true, Ordering::Release);
    }
}

fn query_wlan_native(trigger_scan: bool) -> WifiSnapshot {
    unsafe {
        let mut neg_ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) != 0 {
            return WifiSnapshot {
                on: false,
                ssid: "未连接".to_string(),
                networks: Vec::new(),
            };
        }

        let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let mut connected_ssid = String::new();
        let mut connected = false;
        let mut networks = Vec::new();

        if WlanEnumInterfaces(handle, None, &mut iface_list_ptr) == 0 && !iface_list_ptr.is_null() {
            let count = (*iface_list_ptr).dwNumberOfItems as usize;
            let ifaces = std::slice::from_raw_parts(
                (*iface_list_ptr).InterfaceInfo.as_ptr(),
                count,
            );
            if let Some(iface) = ifaces.first() {
                let guid = iface.InterfaceGuid;
                if trigger_scan {
                    let _ = WlanScan(handle, &guid, None, None, None);
                }

                // Current connection
                let mut data_size = 0u32;
                let mut data_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                if WlanQueryInterface(
                    handle,
                    &guid,
                    wlan_intf_opcode_current_connection,
                    None,
                    &mut data_size,
                    &mut data_ptr,
                    None,
                ) == 0
                    && !data_ptr.is_null()
                {
                    let attrs = &*(data_ptr as *const WLAN_CONNECTION_ATTRIBUTES);
                    let ssid_len = attrs.wlanAssociationAttributes.dot11Ssid.uSSIDLength as usize;
                    if ssid_len > 0 && ssid_len <= 32 {
                        let bytes = &attrs.wlanAssociationAttributes.dot11Ssid.ucSSID[..ssid_len];
                        connected_ssid = String::from_utf8_lossy(bytes).to_string();
                        connected = true;
                    }
                    WlanFreeMemory(data_ptr);
                }

                // Available networks
                let mut net_list_ptr: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
                if WlanGetAvailableNetworkList(handle, &guid, 0, None, &mut net_list_ptr) == 0
                    && !net_list_ptr.is_null()
                {
                    let n_count = (*net_list_ptr).dwNumberOfItems as usize;
                    let items = std::slice::from_raw_parts(
                        (*net_list_ptr).Network.as_ptr(),
                        n_count,
                    );
                    for item in items {
                        let len = item.dot11Ssid.uSSIDLength as usize;
                        if len == 0 || len > 32 {
                            continue;
                        }
                        let ssid =
                            String::from_utf8_lossy(&item.dot11Ssid.ucSSID[..len]).to_string();
                        if networks.iter().any(|n: &WifiNetwork| n.ssid == ssid) {
                            continue;
                        }
                        let is_conn = (item.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED) != 0
                            || (!connected_ssid.is_empty() && ssid == connected_ssid);
                        networks.push(WifiNetwork {
                            ssid,
                            signal: format!("{}%", item.wlanSignalQuality),
                            connected: is_conn,
                        });
                    }
                    // Put connected network first
                    networks.sort_by(|a, b| b.connected.cmp(&a.connected));
                    WlanFreeMemory(net_list_ptr as *const _);
                }
            }
            WlanFreeMemory(iface_list_ptr as *const _);
        }

        let _ = WlanCloseHandle(handle, None);

        WifiSnapshot {
            on: connected || !networks.is_empty(),
            ssid: if connected && !connected_ssid.is_empty() {
                connected_ssid
            } else {
                "未连接".to_string()
            },
            networks,
        }
    }
}

pub fn disconnect_wifi_native() {
    std::thread::spawn(|| unsafe {
        let mut neg_ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if WlanOpenHandle(2, None, &mut neg_ver, &mut handle) == 0 {
            let mut iface_list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            if WlanEnumInterfaces(handle, None, &mut iface_list_ptr) == 0
                && !iface_list_ptr.is_null()
            {
                let count = (*iface_list_ptr).dwNumberOfItems as usize;
                let ifaces = std::slice::from_raw_parts(
                    (*iface_list_ptr).InterfaceInfo.as_ptr(),
                    count,
                );
                if let Some(iface) = ifaces.first() {
                    let _ = WlanDisconnect(handle, &iface.InterfaceGuid, None);
                }
                WlanFreeMemory(iface_list_ptr as *const _);
            }
            let _ = WlanCloseHandle(handle, None);
        }
    });
}

pub fn connect_wifi(ssid: &str) {
    let s = ssid.to_string();
    std::thread::spawn(move || {
        let _ = Command::new("netsh")
            .args(["wlan", "connect", &format!("name={s}")])
            .output();
    });
}

pub fn connect_wifi_with_password(ssid: &str, password: &str) {
    let s = ssid.to_string();
    let p = password.to_string();
    std::thread::spawn(move || {
        let xml = format!(
            r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
    <name>{s}</name>
    <SSIDConfig>
        <SSID>
            <name>{s}</name>
        </SSID>
    </SSIDConfig>
    <connectionType>ESS</connectionType>
    <connectionMode>auto</connectionMode>
    <MSM>
        <security>
            <authEncryption>
                <authentication>WPA2PSK</authentication>
                <encryption>AES</encryption>
                <useOneX>false</useOneX>
            </authEncryption>
            <sharedKey>
                <keyType>passPhrase</keyType>
                <protected>false</protected>
                <keyMaterial>{p}</keyMaterial>
            </sharedKey>
        </security>
    </MSM>
</WLANProfile>"#
        );
        let tmp = std::env::temp_dir().join("win_native_shell_wifi.xml");
        if std::fs::write(&tmp, xml).is_ok() {
            let _ = Command::new("netsh")
                .args(["wlan", "add", "profile", &format!("filename={}", tmp.display())])
                .output();
            let _ = std::fs::remove_file(&tmp);
        }
        let _ = Command::new("netsh")
            .args(["wlan", "connect", &format!("name={s}")])
            .output();
    });
}

// Clean up old set_wifi_enabled helper — handled via RadioController now

// ============================================================================
// 4. Settings URI & Power Actions
// ============================================================================

pub fn open_settings_uri(uri: &str) {
    let wide: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            windows::core::PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn send_key_combo(keys: &[VIRTUAL_KEY]) {
    unsafe {
        let mut inputs = Vec::with_capacity(keys.len() * 2);
        for &k in keys {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: k,
                        ..Default::default()
                    },
                },
            });
        }
        for &k in keys.iter().rev() {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: k,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            });
        }
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn trigger_start_menu() {
    send_key_combo(&[VK_LWIN]);
}

fn enable_shutdown_privilege() -> bool {
    use windows::Win32::Foundation::{GetLastError, HANDLE, ERROR_SUCCESS};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut ok = false;
        let mut luid = std::mem::zeroed();
        if LookupPrivilegeValueW(None, w!("SeShutdownPrivilege"), &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            if AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).is_ok() {
                ok = GetLastError() == ERROR_SUCCESS;
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(token);
        ok
    }
}

#[link(name = "user32")]
extern "system" {
    fn LockWorkStation() -> i32;
    fn ExitWindowsEx(u_flags: u32, dw_reason: u32) -> i32;
}

fn call_set_suspend_state(hibernate: bool) {
    use windows::core::s;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    type FnSetSuspendState = unsafe extern "system" fn(u8, u8, u8) -> u8;
    let _ = enable_shutdown_privilege();
    unsafe {
        if let Ok(hmod) = LoadLibraryW(w!("powrprof.dll")) {
            let mut ok = false;
            if let Some(proc_addr) = GetProcAddress(hmod, s!("SetSuspendState")) {
                let func: FnSetSuspendState = std::mem::transmute(proc_addr);
                ok = func(if hibernate { 1 } else { 0 }, 0, 0) != 0;
            }
            let _ = FreeLibrary(hmod);
            if ok {
                return;
            }
        }
    }
    let _ = Command::new("rundll32.exe")
        .args(["powrprof.dll,SetSuspendState", if hibernate { "1,0,0" } else { "0,1,0" }])
        .spawn();
}

pub fn lock_pc() {
    unsafe {
        if LockWorkStation() == 0 {
            let _ = Command::new("rundll32.exe")
                .args(["user32.dll,LockWorkStation"])
                .spawn();
        }
    }
}

pub fn sleep_pc() {
    std::thread::spawn(|| {
        call_set_suspend_state(false);
    });
}

pub fn hibernate_pc() {
    std::thread::spawn(|| {
        call_set_suspend_state(true);
    });
}

pub fn restart_pc() {
    std::thread::spawn(|| {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const EWX_REBOOT: u32 = 0x0000_0002;
        const EWX_FORCEIFHUNG: u32 = 0x0000_0010;
        const SHTDN_REASON_FLAG_PLANNED: u32 = 0x8000_0000;
        if enable_shutdown_privilege() {
            unsafe {
                if ExitWindowsEx(EWX_REBOOT | EWX_FORCEIFHUNG, SHTDN_REASON_FLAG_PLANNED) != 0 {
                    return;
                }
            }
        }
        let _ = Command::new("shutdown")
            .args(["/r", "/t", "0"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    });
}

pub fn shutdown_pc() {
    std::thread::spawn(|| {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const EWX_SHUTDOWN: u32 = 0x0000_0001;
        const EWX_POWEROFF: u32 = 0x0000_0008;
        const EWX_FORCEIFHUNG: u32 = 0x0000_0010;
        const SHTDN_REASON_FLAG_PLANNED: u32 = 0x8000_0000;
        if enable_shutdown_privilege() {
            unsafe {
                if ExitWindowsEx(
                    EWX_SHUTDOWN | EWX_POWEROFF | EWX_FORCEIFHUNG,
                    SHTDN_REASON_FLAG_PLANNED,
                ) != 0
                {
                    return;
                }
            }
        }
        let _ = Command::new("shutdown")
            .args(["/s", "/t", "0"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RadioStatus {
    pub wifi_on: bool,
    pub bt_on: bool,
    pub airplane_on: bool,
}

struct RadioShared {
    wifi_on: AtomicBool,
    bt_on: AtomicBool,
    airplane_on: AtomicBool,
    pending_wifi: AtomicI16, // -1 none, 0 off, 1 on
    pending_bt: AtomicI16,   // -1 none, 0 off, 1 on
    last_write_ms: Mutex<std::time::Instant>,
    notify_lock: Mutex<()>,
    notify_cv: Condvar,
}

pub struct RadioController {
    shared: Arc<RadioShared>,
}

impl RadioController {
    pub fn new() -> Self {
        let shared = Arc::new(RadioShared {
            wifi_on: AtomicBool::new(true),
            bt_on: AtomicBool::new(false),
            airplane_on: AtomicBool::new(false),
            pending_wifi: AtomicI16::new(-1),
            pending_bt: AtomicI16::new(-1),
            last_write_ms: Mutex::new(std::time::Instant::now() - Duration::from_secs(10)),
            notify_lock: Mutex::new(()),
            notify_cv: Condvar::new(),
        });
        let bg = Arc::clone(&shared);
        std::thread::spawn(move || radio_worker_loop(bg));
        Self { shared }
    }

    pub fn get_status(&self) -> RadioStatus {
        RadioStatus {
            wifi_on: self.shared.wifi_on.load(Ordering::Relaxed),
            bt_on: self.shared.bt_on.load(Ordering::Relaxed),
            airplane_on: self.shared.airplane_on.load(Ordering::Relaxed),
        }
    }

    pub fn set_wifi(&self, on: bool) {
        self.shared.wifi_on.store(on, Ordering::Relaxed);
        if on {
            self.shared.airplane_on.store(false, Ordering::Relaxed);
        }
        if let Ok(mut t) = self.shared.last_write_ms.lock() {
            *t = std::time::Instant::now();
        }
        self.shared
            .pending_wifi
            .store(if on { 1 } else { 0 }, Ordering::Release);
        let _g = self.shared.notify_lock.lock();
        self.shared.notify_cv.notify_one();
    }

    pub fn set_bluetooth(&self, on: bool) {
        self.shared.bt_on.store(on, Ordering::Relaxed);
        if on {
            self.shared.airplane_on.store(false, Ordering::Relaxed);
        }
        if let Ok(mut t) = self.shared.last_write_ms.lock() {
            *t = std::time::Instant::now();
        }
        self.shared
            .pending_bt
            .store(if on { 1 } else { 0 }, Ordering::Release);
        let _g = self.shared.notify_lock.lock();
        self.shared.notify_cv.notify_one();
    }

    pub fn set_airplane(&self, on: bool) {
        self.shared.airplane_on.store(on, Ordering::Relaxed);
        self.shared.wifi_on.store(!on, Ordering::Relaxed);
        self.shared.bt_on.store(!on, Ordering::Relaxed);
        if let Ok(mut t) = self.shared.last_write_ms.lock() {
            *t = std::time::Instant::now();
        }
        let target = if !on { 1 } else { 0 };
        self.shared.pending_wifi.store(target, Ordering::Release);
        self.shared.pending_bt.store(target, Ordering::Release);
        let _g = self.shared.notify_lock.lock();
        self.shared.notify_cv.notify_one();
    }
}

fn query_airplane_registry() -> bool {
    unsafe {
        let mut val: u32 = 0;
        let mut sz = std::mem::size_of::<u32>() as u32;
        let res = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\RadioManagement\\SystemRadioState"),
            None,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut sz),
        );
        res.is_ok() && val != 0
    }
}

fn radio_worker_loop(shared: Arc<RadioShared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let apply_radios = |wifi_target: Option<bool>, bt_target: Option<bool>| {
        let Ok(op) = Radio::GetRadiosAsync() else {
            return;
        };
        let Ok(radios) = op.get() else {
            return;
        };
        for radio in radios {
            let Ok(kind) = radio.Kind() else {
                continue;
            };
            let target_opt = if kind == RadioKind::WiFi {
                wifi_target
            } else if kind == RadioKind::Bluetooth {
                bt_target
            } else {
                None
            };
            if let Some(enable) = target_opt {
                let st = if enable {
                    RadioState::On
                } else {
                    RadioState::Off
                };
                if let Ok(set_op) = radio.SetStateAsync(st) {
                    let _ = set_op.get();
                }
            }
        }
    };

    let poll_radios = |shared: &Arc<RadioShared>| {
        let in_grace = shared
            .last_write_ms
            .lock()
            .map(|t| t.elapsed() < Duration::from_millis(1200))
            .unwrap_or(false);
        if in_grace {
            return;
        }
        let airplane = query_airplane_registry();
        shared.airplane_on.store(airplane, Ordering::Relaxed);

        if let Ok(op) = Radio::GetRadiosAsync() {
            if let Ok(radios) = op.get() {
                let mut found_wifi = false;
                let mut wifi_on = false;
                let mut found_bt = false;
                let mut bt_on = false;
                for radio in radios {
                    if let (Ok(kind), Ok(state)) = (radio.Kind(), radio.State()) {
                        if kind == RadioKind::WiFi {
                            found_wifi = true;
                            if state == RadioState::On {
                                wifi_on = true;
                            }
                        } else if kind == RadioKind::Bluetooth {
                            found_bt = true;
                            if state == RadioState::On {
                                bt_on = true;
                            }
                        }
                    }
                }
                if found_wifi {
                    shared.wifi_on.store(wifi_on, Ordering::Relaxed);
                }
                if found_bt {
                    shared.bt_on.store(bt_on, Ordering::Relaxed);
                }
            }
        }
    };

    // Initial immediate sync at startup
    poll_radios(&shared);

    loop {
        let w = shared.pending_wifi.swap(-1, Ordering::AcqRel);
        let b = shared.pending_bt.swap(-1, Ordering::AcqRel);
        if w >= 0 || b >= 0 {
            apply_radios(
                if w >= 0 { Some(w == 1) } else { None },
                if b >= 0 { Some(b == 1) } else { None },
            );
            std::thread::sleep(Duration::from_millis(120));
            poll_radios(&shared);
            continue;
        }

        if let Ok(guard) = shared.notify_lock.lock() {
            let _ = shared
                .notify_cv
                .wait_timeout(guard, Duration::from_millis(900));
        }

        // Re-check pending before polling
        if shared.pending_wifi.load(Ordering::Acquire) < 0
            && shared.pending_bt.load(Ordering::Acquire) < 0
        {
            poll_radios(&shared);
        }
    }
}
