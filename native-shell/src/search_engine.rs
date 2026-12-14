use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::core::{w, BSTR, GUID, PCWSTR, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IDispatch,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, DISPATCH_FLAGS, DISPATCH_METHOD,
    DISPATCH_PROPERTYGET, DISPPARAMS,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, ShellExecuteW,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::taskbar::get_cached_256_icon;

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(hwnd: HWND) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CloseClipboard() -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut std::ffi::c_void;
    fn GlobalLock(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
}

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchFilter {
    All,
    Apps,
    Files,
    Settings,
    Commands,
}

impl SearchFilter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Apps,
            Self::Apps => Self::Files,
            Self::Files => Self::Settings,
            Self::Settings => Self::Commands,
            Self::Commands => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Apps => "应用",
            Self::Files => "文件",
            Self::Settings => "设置",
            Self::Commands => "命令",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchKind {
    App,
    Setting,
    ControlPanel,
    Document,
    Folder,
    Media,
    File,
    Calculator,
    Command,
}

impl SearchKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::App => "应用",
            Self::Setting => "设置",
            Self::ControlPanel => "控制面板",
            Self::Document => "文档",
            Self::Folder => "文件夹",
            Self::Media => "媒体",
            Self::File => "文件",
            Self::Calculator => "计算",
            Self::Command => "命令",
        }
    }

    pub fn matches_filter(self, filter: SearchFilter) -> bool {
        match filter {
            SearchFilter::All => true,
            SearchFilter::Apps => matches!(self, Self::App),
            SearchFilter::Files => matches!(self, Self::Document | Self::Folder | Self::Media | Self::File),
            SearchFilter::Settings => matches!(self, Self::Setting | Self::ControlPanel),
            SearchFilter::Commands => matches!(self, Self::Calculator | Self::Command),
        }
    }
}

#[derive(Clone, Debug)]
pub enum SearchAction {
    LaunchShellPath(String),
    LaunchAppsFolder(String),
    LaunchControlPanel(String),
    LaunchCmd(String, Option<String>),
    CopyText(String),
    ExplorerSearch(String),
    WebSearch(String),
}

#[derive(Clone)]
pub struct SearchResult {
    pub title: String,
    pub subtitle: String,
    pub kind: SearchKind,
    pub action: SearchAction,
    pub icon_path: String,
    pub pixels_256: Option<Arc<Vec<u32>>>,
    pub score: i32,
}

#[derive(Clone, Copy, Default)]
pub struct CategoryCounts {
    pub all: usize,
    pub apps: usize,
    pub files: usize,
    pub settings: usize,
    pub commands: usize,
}

#[derive(Clone)]
struct LocalEntry {
    title: String,
    title_lower: String,
    keywords_lower: String,
    subtitle: String,
    kind: SearchKind,
    action: SearchAction,
    icon_path: String,
    base_boost: i32,
}

struct SearchShared {
    query: String,
    filter: SearchFilter,
    seq: u64,
    results: Vec<SearchResult>,
    counts: CategoryCounts,
    results_seq: u64,
    searching: bool,
    dirty: bool,
}

pub struct SearchEngine {
    shared: Arc<(Mutex<SearchShared>, Condvar)>,
}

impl SearchEngine {
    pub fn start() -> Self {
        let shared = Arc::new((
            Mutex::new(SearchShared {
                query: String::new(),
                filter: SearchFilter::All,
                seq: 0,
                results: Vec::new(),
                counts: CategoryCounts::default(),
                results_seq: 0,
                searching: false,
                dirty: false,
            }),
            Condvar::new(),
        ));

        let worker_shared = Arc::clone(&shared);
        std::thread::spawn(move || search_worker_loop(worker_shared));

        Self { shared }
    }

    pub fn set_query(&self, query: &str, filter: SearchFilter) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            if st.query != query || st.filter != filter {
                st.query = query.to_string();
                st.filter = filter;
                st.seq = st.seq.wrapping_add(1);
                if query.trim().is_empty() {
                    st.results.clear();
                    st.counts = CategoryCounts::default();
                    st.results_seq = st.seq;
                    st.searching = false;
                    st.dirty = true;
                } else {
                    st.searching = true;
                }
                cv.notify_one();
            }
        }
    }

    /// Returns Some((results, counts, is_searching)) when new results are ready.
    pub fn take_updates(&self) -> Option<(Vec<SearchResult>, CategoryCounts, bool)> {
        let (lock, _) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            if st.dirty {
                st.dirty = false;
                return Some((st.results.clone(), st.counts, st.searching));
            }
        }
        None
    }

    pub fn execute_result(res: &SearchResult, open_location: bool) {
        if open_location {
            if let SearchAction::LaunchShellPath(ref p) = res.action {
                if Path::new(p).exists() {
                    shell_open("explorer.exe", Some(&format!("/select,\"{}\"", p)));
                    return;
                }
            }
        }

        match &res.action {
            SearchAction::LaunchShellPath(path) => shell_open(path, None),
            SearchAction::LaunchAppsFolder(aumid) => {
                shell_open("explorer.exe", Some(&format!("shell:AppsFolder\\{}", aumid)));
            }
            SearchAction::LaunchControlPanel(clsid_path) => {
                shell_open("explorer.exe", Some(&format!("shell:{}", clsid_path)));
            }
            SearchAction::LaunchCmd(cmd, args) => shell_open(cmd, args.as_deref()),
            SearchAction::CopyText(text) => copy_to_clipboard(text),
            SearchAction::ExplorerSearch(q) => {
                let enc = url_encode(q);
                shell_open(&format!("search-ms:query={}", enc), None);
            }
            SearchAction::WebSearch(q) => {
                let enc = url_encode(q);
                shell_open(&format!("https://www.bing.com/search?q={}", enc), None);
            }
        }
    }
}

fn shell_open(file: &str, params: Option<&str>) {
    let file_owned = file.to_string();
    let params_owned = params.map(|p| p.to_string());
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let file_w: Vec<u16> = file_owned.encode_utf16().chain(std::iter::once(0)).collect();
        let params_w: Option<Vec<u16>> = params_owned
            .as_deref()
            .map(|p| p.encode_utf16().chain(std::iter::once(0)).collect());
        let p_ptr = params_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file_w.as_ptr()),
            p_ptr,
            None,
            SW_SHOWNORMAL,
        );
    });
}

fn copy_to_clipboard(text: &str) {
    unsafe {
        if OpenClipboard(HWND::default()) == 0 {
            return;
        }
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * std::mem::size_of::<u16>();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hmem);
                let _ = SetClipboardData(CF_UNICODETEXT, hmem);
            }
        }
        let _ = CloseClipboard();
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

// ============================================================================
// Worker Thread: Local Catalog + Native Windows Search SystemIndex (WSearch)
// ============================================================================

fn search_worker_loop(shared: Arc<(Mutex<SearchShared>, Condvar)>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    // Build instant local index (AppsFolder + Start Menu + Control Panel + Win11 Settings + Desktop)
    let mut catalog = build_local_catalog();
    let mut wsearch = WSearchClient::connect();
    let mut last_seq = 0u64;
    let mut catalog_refresh_ticks = 0u32;

    loop {
        let (query, filter, seq) = {
            let (lock, cv) = &*shared;
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            while st.seq == last_seq {
                let res = cv.wait_timeout(st, Duration::from_secs(30));
                match res {
                    Ok((guard, timeout)) => {
                        st = guard;
                        if timeout.timed_out() {
                            catalog_refresh_ticks += 1;
                            if catalog_refresh_ticks >= 4 {
                                catalog_refresh_ticks = 0;
                                drop(st);
                                catalog = build_local_catalog();
                                st = match lock.lock() {
                                    Ok(g) => g,
                                    Err(_) => return,
                                };
                            }
                        }
                    }
                    Err(_) => return,
                }
            }
            (st.query.clone(), st.filter, st.seq)
        };
        last_seq = seq;

        let trimmed = query.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Phase 1: Instant local results (< 2ms: Calculator, Apps, Settings, Control Panel, Start Menu, Desktop, Commands)
        let mut all_hits = search_local_catalog(&catalog, trimmed);
        if let Some(calc) = try_eval_calculator(trimmed) {
            all_hits.push(calc);
        }
        add_direct_command_hits(&mut all_hits, trimmed);
        sort_and_dedup(&mut all_hits);

        publish_hits(&shared, seq, filter, &all_hits, true);

        // Short debounce before querying Windows Search SystemIndex so fast typing stays silky smooth
        std::thread::sleep(Duration::from_millis(35));
        if current_seq(&shared) != seq {
            continue;
        }

        // Phase 2: Query native Windows Search SystemIndex (entire indexed PC: documents, files, folders, full-text)
        if wsearch.is_none() {
            wsearch = WSearchClient::connect();
        }
        if let Some(ref mut ws) = wsearch {
            let ws_hits = ws.query(trimmed);
            if current_seq(&shared) != seq {
                continue;
            }
            all_hits.extend(ws_hits);
        }

        // Always append Explorer full search & Web search fallbacks at the bottom
        all_hits.push(SearchResult {
            title: format!("在资源管理器中搜索 “{}”", trimmed),
            subtitle: "调用 Windows 资源管理器全盘检索全部文件".to_string(),
            kind: SearchKind::Command,
            action: SearchAction::ExplorerSearch(trimmed.to_string()),
            icon_path: String::new(),
            pixels_256: None,
            score: -50,
        });
        all_hits.push(SearchResult {
            title: format!("在网页中搜索 “{}”", trimmed),
            subtitle: "使用默认浏览器打开 Bing 搜索".to_string(),
            kind: SearchKind::Command,
            action: SearchAction::WebSearch(trimmed.to_string()),
            icon_path: String::new(),
            pixels_256: None,
            score: -60,
        });

        sort_and_dedup(&mut all_hits);
        publish_hits(&shared, seq, filter, &all_hits, false);
    }
}

fn current_seq(shared: &Arc<(Mutex<SearchShared>, Condvar)>) -> u64 {
    shared.0.lock().map(|g| g.seq).unwrap_or(0)
}

fn publish_hits(
    shared: &Arc<(Mutex<SearchShared>, Condvar)>,
    seq: u64,
    filter: SearchFilter,
    all_hits: &[SearchResult],
    still_searching: bool,
) {
    let mut counts = CategoryCounts::default();
    for h in all_hits {
        counts.all += 1;
        if h.kind.matches_filter(SearchFilter::Apps) {
            counts.apps += 1;
        } else if h.kind.matches_filter(SearchFilter::Files) {
            counts.files += 1;
        } else if h.kind.matches_filter(SearchFilter::Settings) {
            counts.settings += 1;
        } else if h.kind.matches_filter(SearchFilter::Commands) {
            counts.commands += 1;
        }
    }

    let mut filtered: Vec<SearchResult> = all_hits
        .iter()
        .filter(|h| h.kind.matches_filter(filter))
        .take(12)
        .cloned()
        .collect();

    // Populate 256px Shell icons off the UI thread for the visible top items
    for item in filtered.iter_mut().take(10) {
        if item.pixels_256.is_none() && !item.icon_path.is_empty() {
            let (px, _) = get_cached_256_icon(&item.icon_path);
            item.pixels_256 = px;
        }
    }

    if let Ok(mut st) = shared.0.lock() {
        if st.seq == seq {
            st.results = filtered;
            st.counts = counts;
            st.results_seq = seq;
            st.searching = still_searching;
            st.dirty = true;
        }
    }
}

// ============================================================================
// Native COM ADODB.Connection -> Provider=Search.CollatorDSO (SystemIndex)
// ============================================================================

struct WSearchClient {
    conn: IDispatch,
}

impl WSearchClient {
    fn connect() -> Option<Self> {
        unsafe {
            let clsid = CLSIDFromProgID(w!("ADODB.Connection")).ok()?;
            let conn: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER).ok()?;
            let conn_str =
                VARIANT::from(BSTR::from("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';"));
            disp_invoke(&conn, "Open", DISPATCH_METHOD, &mut [conn_str])?;
            Some(Self { conn })
        }
    }

    fn query(&mut self, raw_query: &str) -> Vec<SearchResult> {
        let escaped = raw_query.replace('\'', "''").replace('"', "");
        if escaped.is_empty() {
            return Vec::new();
        }

        let mut results = Vec::new();
        let mut seen_paths = HashSet::new();

        // 1. Filename / display name match across the entire Windows Search SystemIndex
        let sql_name = format!(
            "SELECT TOP 24 System.ItemNameDisplay, System.ItemPathDisplay, System.ItemTypeText \
             FROM SystemIndex \
             WHERE System.ItemNameDisplay LIKE '%{}%' \
             ORDER BY System.DateModified DESC",
            escaped
        );
        self.run_sql(&sql_name, 140, &mut seen_paths, &mut results);

        // 2. Full-text content & metadata search (just like Windows 11 Search!)
        if raw_query.chars().count() >= 2 && results.len() < 16 {
            let sql_ft = format!(
                "SELECT TOP 16 System.ItemNameDisplay, System.ItemPathDisplay, System.ItemTypeText \
                 FROM SystemIndex \
                 WHERE FREETEXT('{}') \
                 ORDER BY System.Search.Rank DESC",
                escaped
            );
            self.run_sql(&sql_ft, 75, &mut seen_paths, &mut results);
        }

        results
    }

    fn run_sql(
        &mut self,
        sql: &str,
        base_score: i32,
        seen_paths: &mut HashSet<String>,
        out: &mut Vec<SearchResult>,
    ) {
        unsafe {
            let arg = VARIANT::from(BSTR::from(sql));
            let Some(rs_var) = disp_invoke(&self.conn, "Execute", DISPATCH_METHOD, &mut [arg]) else {
                return;
            };
            let Ok(rs) = IDispatch::try_from(&rs_var) else {
                return;
            };

            let mut rows = 0;
            while rows < 28 {
                let Some(eof_var) = disp_invoke(&rs, "EOF", DISPATCH_PROPERTYGET, &mut []) else {
                    break;
                };
                if bool::try_from(&eof_var).unwrap_or(true) {
                    break;
                }

                if let Some(fields_var) = disp_invoke(&rs, "Fields", DISPATCH_PROPERTYGET, &mut []) {
                    if let Ok(fields) = IDispatch::try_from(&fields_var) {
                        let name = read_field_str(&fields, 0).unwrap_or_default();
                        let path = read_field_str(&fields, 1).unwrap_or_default();
                        let type_text = read_field_str(&fields, 2).unwrap_or_default();

                        if !name.is_empty() && !path.is_empty() {
                            let key = path.to_ascii_lowercase();
                            if seen_paths.insert(key) {
                                let kind = classify_file_kind(&path, &type_text);
                                let subtitle = if type_text.is_empty() {
                                    path.clone()
                                } else {
                                    format!("{} · {}", type_text, path)
                                };
                                out.push(SearchResult {
                                    title: name,
                                    subtitle,
                                    kind,
                                    action: SearchAction::LaunchShellPath(path.clone()),
                                    icon_path: path,
                                    pixels_256: None,
                                    score: base_score - (rows as i32) * 2,
                                });
                            }
                        }
                    }
                }

                if disp_invoke(&rs, "MoveNext", DISPATCH_METHOD, &mut []).is_none() {
                    break;
                }
                rows += 1;
            }
            let _ = disp_invoke(&rs, "Close", DISPATCH_METHOD, &mut []);
        }
    }
}

unsafe fn read_field_str(fields: &IDispatch, index: i32) -> Option<String> {
    let idx_arg = VARIANT::from(index);
    let field_var = disp_invoke(fields, "Item", DISPATCH_PROPERTYGET, &mut [idx_arg])?;
    let field = IDispatch::try_from(&field_var).ok()?;
    let val_var = disp_invoke(&field, "Value", DISPATCH_PROPERTYGET, &mut [])?;
    let bstr = BSTR::try_from(&val_var).ok()?;
    Some(bstr.to_string())
}

unsafe fn disp_invoke(
    disp: &IDispatch,
    name: &str,
    flags: DISPATCH_FLAGS,
    args_rev: &mut [VARIANT],
) -> Option<VARIANT> {
    let wname: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let name_ptr = PCWSTR(wname.as_ptr());
    let mut dispid = 0i32;
    disp.GetIDsOfNames(&GUID::zeroed(), &name_ptr, 1, 0, &mut dispid)
        .ok()?;

    let dp = DISPPARAMS {
        rgvarg: if args_rev.is_empty() {
            std::ptr::null_mut()
        } else {
            args_rev.as_mut_ptr()
        },
        rgdispidNamedArgs: std::ptr::null_mut(),
        cArgs: args_rev.len() as u32,
        cNamedArgs: 0,
    };

    let mut result = VARIANT::default();
    disp.Invoke(
        dispid,
        &GUID::zeroed(),
        0,
        flags,
        &dp,
        Some(&mut result),
        None,
        None,
    )
    .ok()?;
    Some(result)
}

fn classify_file_kind(path: &str, type_text: &str) -> SearchKind {
    let p = Path::new(path);
    if p.is_dir() || type_text.contains("文件夹") || type_text.eq_ignore_ascii_case("File folder") {
        return SearchKind::Folder;
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "exe" | "lnk" | "appref-ms" | "msi" | "bat" | "cmd" => SearchKind::App,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv"
        | "json" | "xml" | "html" | "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "java" => {
            SearchKind::Document
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "mp4" | "mkv" | "mov"
        | "avi" | "mp3" | "wav" | "flac" => SearchKind::Media,
        _ => SearchKind::File,
    }
}

// ============================================================================
// Local Instant Catalog: AppsFolder + ControlPanel + Start Menu + Desktop + Settings
// ============================================================================

fn build_local_catalog() -> Vec<LocalEntry> {
    let mut entries = Vec::with_capacity(450);
    let mut seen_apps = HashSet::new();

    // 1. All Installed Win32 + UWP + Store + PWA Apps from shell:AppsFolder
    for (name, parsing) in enum_shell_folder("shell:AppsFolder") {
        let key = name.to_ascii_lowercase();
        seen_apps.insert(key);
        entries.push(LocalEntry {
            title_lower: name.to_ascii_lowercase(),
            keywords_lower: parsing.to_ascii_lowercase(),
            subtitle: "已安装的应用".to_string(),
            kind: SearchKind::App,
            icon_path: format!("shell:AppsFolder\\{}", parsing),
            action: SearchAction::LaunchAppsFolder(parsing),
            title: name,
            base_boost: 260,
        });
    }

    // 2. Native Control Panel applets from shell:ControlPanelFolder
    for (name, parsing) in enum_shell_folder("shell:ControlPanelFolder") {
        entries.push(LocalEntry {
            title_lower: name.to_ascii_lowercase(),
            keywords_lower: format!("control panel 控制面板 {}", name.to_ascii_lowercase()),
            subtitle: "控制面板项".to_string(),
            kind: SearchKind::ControlPanel,
            icon_path: format!("shell:{}", parsing),
            action: SearchAction::LaunchControlPanel(parsing),
            title: name,
            base_boost: 190,
        });
    }

    // 3. Start Menu & Pinned TaskBar shortcuts (catches any portable/custom shortcuts)
    let mut shortcut_dirs = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        shortcut_dirs.push(
            PathBuf::from(&appdata)
                .join("Microsoft")
                .join("Internet Explorer")
                .join("Quick Launch")
                .join("User Pinned")
                .join("TaskBar"),
        );
        shortcut_dirs.push(
            PathBuf::from(&appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        shortcut_dirs.push(
            PathBuf::from(progdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    for dir in shortcut_dirs {
        scan_dir_entries(&dir, 3, true, &mut seen_apps, &mut entries);
    }

    // 4. Desktop & Documents quick-access files (instant even before WSearch indexes brand-new files)
    let mut user_dirs = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        user_dirs.push(PathBuf::from(&profile).join("Desktop"));
    }
    let d_desktop = PathBuf::from(r"D:\桌面");
    if d_desktop.exists() {
        user_dirs.push(d_desktop);
    }
    let mut seen_files = HashSet::new();
    for dir in user_dirs {
        scan_dir_entries(&dir, 2, false, &mut seen_files, &mut entries);
    }

    // 5. Complete Windows 11 Settings (ms-settings:*) & Classic System Admin Tools
    add_windows_settings_and_tools(&mut entries);

    entries
}

fn enum_shell_folder(parsing_name: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let wide: Vec<u16> = parsing_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let Ok(folder): windows::core::Result<IShellItem> =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
        else {
            return out;
        };
        let Ok(enumerator): windows::core::Result<IEnumShellItems> =
            folder.BindToHandler(None, &BHID_EnumItems)
        else {
            return out;
        };

        loop {
            let mut arr: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enumerator.Next(&mut arr, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            if let Some(item) = arr[0].take() {
                let name = item
                    .GetDisplayName(SIGDN_NORMALDISPLAY)
                    .ok()
                    .map(|p| {
                        let s = p.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(p.0 as *const _));
                        s
                    })
                    .unwrap_or_default();
                let parsing = item
                    .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
                    .ok()
                    .map(|p| {
                        let s = p.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(p.0 as *const _));
                        s
                    })
                    .unwrap_or_default();
                if !name.is_empty() && !parsing.is_empty() {
                    out.push((name, parsing));
                }
            }
        }
    }
    out
}

fn scan_dir_entries(
    dir: &Path,
    depth: usize,
    shortcuts_only: bool,
    seen: &mut HashSet<String>,
    out: &mut Vec<LocalEntry>,
) {
    if depth == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if !shortcuts_only {
                let name = entry.file_name().to_string_lossy().to_string();
                let path_str = path.to_string_lossy().to_string();
                if !name.starts_with('.') && seen.insert(path_str.to_ascii_lowercase()) {
                    out.push(LocalEntry {
                        title_lower: name.to_ascii_lowercase(),
                        keywords_lower: path_str.to_ascii_lowercase(),
                        subtitle: format!("文件夹 · {}", path_str),
                        kind: SearchKind::Folder,
                        action: SearchAction::LaunchShellPath(path_str.clone()),
                        icon_path: path_str,
                        title: name,
                        base_boost: 150,
                    });
                }
            }
            scan_dir_entries(&path, depth - 1, shortcuts_only, seen, out);
        } else if ft.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if shortcuts_only {
                if ext != "lnk" && ext != "appref-ms" {
                    continue;
                }
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                if stem.is_empty() {
                    continue;
                }
                let lower = stem.to_ascii_lowercase();
                if !seen.insert(lower.clone()) {
                    continue;
                }
                let path_str = path.to_string_lossy().to_string();
                out.push(LocalEntry {
                    title_lower: lower,
                    keywords_lower: path_str.to_ascii_lowercase(),
                    subtitle: "应用快捷方式".to_string(),
                    kind: SearchKind::App,
                    action: SearchAction::LaunchShellPath(path_str.clone()),
                    icon_path: path_str,
                    title: stem,
                    base_boost: 245,
                });
            } else {
                if ext == "ini" || ext == "tmp" {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let path_str = path.to_string_lossy().to_string();
                if !seen.insert(path_str.to_ascii_lowercase()) {
                    continue;
                }
                let kind = classify_file_kind(&path_str, "");
                let display_title = if ext == "lnk" {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&name)
                        .to_string()
                } else {
                    name
                };
                out.push(LocalEntry {
                    title_lower: display_title.to_ascii_lowercase(),
                    keywords_lower: path_str.to_ascii_lowercase(),
                    subtitle: format!("桌面 · {}", path_str),
                    kind,
                    action: SearchAction::LaunchShellPath(path_str.clone()),
                    icon_path: path_str,
                    title: display_title,
                    base_boost: 170,
                });
            }
        }
    }
}

fn add_windows_settings_and_tools(out: &mut Vec<LocalEntry>) {
    // Full Windows 11 Settings URI catalog (bilingual Chinese + English keywords)
    let settings: &[(&str, &str, &str)] = &[
        ("Windows 设置", "ms-settings:", "settings 系统 设置 主页"),
        ("显示设置", "ms-settings:display", "display 屏幕 分辨率 刷新率 缩放 亮度 夜间模式 hdr 多显示器"),
        ("声音设置", "ms-settings:sound", "sound audio 音量 扬声器 麦克风 耳机 音频 输入 输出"),
        ("通知设置", "ms-settings:notifications", "notifications 通知 勿扰 专注助手"),
        ("电源和电池", "ms-settings:powersleep", "power battery sleep 电源 电池 睡眠 节能 息屏 休眠"),
        ("存储设置", "ms-settings:storagesense", "storage disk 存储 空间 清理 磁盘 垃圾"),
        ("多任务处理", "ms-settings:multitasking", "multitasking 贴靠 分屏 虚拟桌面 alt+tab"),
        ("剪贴板设置", "ms-settings:clipboard", "clipboard 剪贴板 历史记录 同步"),
        ("远程桌面设置", "ms-settings:remotedesktop", "rdp remote desktop 远程桌面"),
        ("关于本机 / 系统信息", "ms-settings:about", "about system info 关于 系统 电脑配置 内存 cpu 版本 重命名"),
        ("蓝牙和其他设备", "ms-settings:bluetooth", "bluetooth devices 蓝牙 设备 耳机 音箱 配对"),
        ("打印机和扫描仪", "ms-settings:printers", "printer scanner 打印机 扫描仪"),
        ("鼠标设置", "ms-settings:mousetouchpad", "mouse 鼠标 指针 速度 滚轮"),
        ("触摸板设置", "ms-settings:devices-touchpad", "touchpad 触摸板 手势 三指"),
        ("网络和 Internet", "ms-settings:network", "network internet 网络 上网 状态"),
        ("Wi-Fi / 无线网络", "ms-settings:network-wifi", "wifi wlan 无线网络 热点 连接"),
        ("以太网 / 有线网络", "ms-settings:network-ethernet", "ethernet 有线网络 网线 ip dns"),
        ("VPN 设置", "ms-settings:network-vpn", "vpn 虚拟专用网络 代理"),
        ("网络代理设置", "ms-settings:network-proxy", "proxy 代理 端口 clash http"),
        ("移动热点", "ms-settings:network-mobilehotspot", "hotspot 移动热点 共享网络"),
        ("个性化设置", "ms-settings:personalization", "personalization 个性化 外观"),
        ("背景与壁纸", "ms-settings:personalization-background", "wallpaper background 壁纸 背景 幻灯片"),
        ("颜色与深色模式", "ms-settings:colors", "color dark light theme 颜色 深色 浅色 主题 透明 强调色"),
        ("主题设置", "ms-settings:themes", "themes 主题 图标 光标 音效"),
        ("锁屏界面", "ms-settings:lockscreen", "lockscreen 锁屏 屏保 聚焦"),
        ("任务栏设置", "ms-settings:taskbar", "taskbar 任务栏 托盘 隐藏"),
        ("开始菜单设置", "ms-settings:personalization-start", "start menu 开始菜单 固定"),
        ("字体设置", "ms-settings:fonts", "fonts 字体 安装字体"),
        ("已安装的应用 / 卸载程序", "ms-settings:appsfeatures", "apps uninstall 安装的应用 卸载 软件 管理"),
        ("默认应用", "ms-settings:defaultapps", "default apps 默认应用 默认浏览器 打开方式"),
        ("开机启动应用", "ms-settings:startupapps", "startup 开机启动 自启动 启动项"),
        ("账户设置", "ms-settings:yourinfo", "account 账户 用户 头像 微软账号"),
        ("登录选项 (PIN / 指纹 / 人脸)", "ms-settings:signinoptions", "signin password pin hello 指纹 密码 登录 人脸"),
        ("时间和语言", "ms-settings:dateandtime", "date time clock 日期 时间 时区 自动同步"),
        ("语言和区域", "ms-settings:regionlanguage", "language region 语言 中文 英文 区域 输入法"),
        ("输入法与键入", "ms-settings:typing", "typing ime keyboard 输入法 拼音 键盘 拼写"),
        ("游戏模式", "ms-settings:gaming-gamemode", "game mode xbox 游戏模式 录屏"),
        ("辅助功能", "ms-settings:easeofaccess-display", "accessibility 辅助功能 放大镜 高对比度 讲述人"),
        ("隐私和安全性", "ms-settings:privacy", "privacy security 隐私 安全 权限"),
        ("Windows 安全中心 / 杀毒防火墙", "ms-settings:windowsdefender", "defender security virus firewall 杀毒 防火墙 安全中心 病毒"),
        ("位置权限", "ms-settings:privacy-location", "location 位置 定位"),
        ("相机权限", "ms-settings:privacy-webcam", "camera webcam 相机 摄像头"),
        ("麦克风权限", "ms-settings:privacy-microphone", "microphone 麦克风 录音 权限"),
        ("Windows 更新", "ms-settings:windowsupdate", "update windows update 更新 补丁 升级 系统更新"),
        ("系统恢复与重置电脑", "ms-settings:recovery", "recovery reset 恢复 重置 高级启动 还原"),
        ("疑难解答", "ms-settings:troubleshoot", "troubleshoot 疑难解答 修复 诊断"),
        ("开发者选项", "ms-settings:developers", "developer 开发者模式 终端 sudo 符号链接"),
        ("Windows 激活", "ms-settings:activation", "activation 激活 密钥 许可证"),
        ("系统环境变量", "rundll32.exe", "env path 环境变量 高级系统设置"),
    ];

    for &(title, uri, kw) in settings {
        let action = if uri == "rundll32.exe" {
            SearchAction::LaunchCmd(
                "rundll32.exe".to_string(),
                Some("sysdm.cpl,EditEnvironmentVariables".to_string()),
            )
        } else {
            SearchAction::LaunchShellPath(uri.to_string())
        };
        out.push(LocalEntry {
            title: title.to_string(),
            title_lower: title.to_ascii_lowercase(),
            keywords_lower: format!("{} {}", title.to_ascii_lowercase(), kw.to_ascii_lowercase()),
            subtitle: format!("Windows 设置 · {}", uri),
            kind: SearchKind::Setting,
            action,
            icon_path: r"C:\Windows\ImmersiveControlPanel\SystemSettings.exe".to_string(),
            base_boost: 215,
        });
    }

    // Classic Windows System Tools & Admin Consoles
    let tools: &[(&str, &str, &str, &str)] = &[
        ("任务管理器", "taskmgr.exe", "taskmgr task manager 进程 性能 内存 cpu gpu 任务管理器", r"C:\Windows\System32\Taskmgr.exe"),
        ("命令提示符 (CMD)", "cmd.exe", "cmd command prompt 命令行 黑框 终端", r"C:\Windows\System32\cmd.exe"),
        ("Windows PowerShell", "powershell.exe", "powershell ps 终端 脚本 命令行", r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
        ("注册表编辑器", "regedit.exe", "regedit registry 注册表", r"C:\Windows\regedit.exe"),
        ("设备管理器", "devmgmt.msc", "devmgmt device manager 驱动 硬件 设备管理器", r"C:\Windows\System32\mmc.exe"),
        ("服务管理器", "services.msc", "services 服务 后台服务 wsearch", r"C:\Windows\System32\mmc.exe"),
        ("磁盘管理", "diskmgmt.msc", "diskmgmt disk 分区 硬盘 磁盘管理", r"C:\Windows\System32\mmc.exe"),
        ("控制面板", "control.exe", "control panel 控制面板", r"C:\Windows\System32\control.exe"),
        ("网络连接 (ncpa.cpl)", "ncpa.cpl", "ncpa network adapter 网卡 适配器 网络连接", r"C:\Windows\System32\control.exe"),
        ("程序和功能 (appwiz.cpl)", "appwiz.cpl", "appwiz uninstall 卸载 程序和功能", r"C:\Windows\System32\control.exe"),
        ("高级系统设置 (sysdm.cpl)", "sysdm.cpl", "sysdm system properties 环境变量 计算机名 高级系统设置", r"C:\Windows\System32\control.exe"),
        ("系统配置 (msconfig)", "msconfig.exe", "msconfig 引导 启动 系统配置", r"C:\Windows\System32\msconfig.exe"),
        ("DirectX 诊断工具 (dxdiag)", "dxdiag.exe", "dxdiag directx 显卡 硬件诊断", r"C:\Windows\System32\dxdiag.exe"),
        ("远程桌面连接 (mstsc)", "mstsc.exe", "mstsc rdp remote 远程桌面连接", r"C:\Windows\System32\mstsc.exe"),
        ("磁盘清理", "cleanmgr.exe", "cleanmgr clean disk 磁盘清理 清理垃圾", r"C:\Windows\System32\cleanmgr.exe"),
        ("记事本", "notepad.exe", "notepad 记事本 文本编辑", r"C:\Windows\System32\notepad.exe"),
        ("计算器", "calc.exe", "calc calculator 计算器 算数", r"C:\Windows\System32\calc.exe"),
        ("画图", "mspaint.exe", "paint mspaint 画图 绘图", r"C:\Windows\System32\mspaint.exe"),
        ("资源监视器", "resmon.exe", "resmon resource monitor 资源监视器 磁盘 网络", r"C:\Windows\System32\perfmon.exe"),
        ("事件查看器", "eventvwr.msc", "eventvwr event viewer 日志 事件查看器", r"C:\Windows\System32\mmc.exe"),
        ("本地组策略编辑器", "gpedit.msc", "gpedit group policy 组策略", r"C:\Windows\System32\mmc.exe"),
    ];

    for &(title, cmd, kw, icon) in tools {
        out.push(LocalEntry {
            title: title.to_string(),
            title_lower: title.to_ascii_lowercase(),
            keywords_lower: format!("{} {} {}", title.to_ascii_lowercase(), cmd, kw),
            subtitle: format!("系统工具 · {}", cmd),
            kind: SearchKind::App,
            action: SearchAction::LaunchShellPath(cmd.to_string()),
            icon_path: icon.to_string(),
            base_boost: 220,
        });
    }
}

// ============================================================================
// Fuzzy / Substring Ranking + Direct Commands + Calculator
// ============================================================================

fn search_local_catalog(catalog: &[LocalEntry], raw_query: &str) -> Vec<SearchResult> {
    let q = raw_query.to_ascii_lowercase();
    let tokens: Vec<&str> = q.split_whitespace().collect();
    let mut hits = Vec::new();

    for entry in catalog {
        let mut score = 0i32;
        if entry.title_lower == q {
            score = 1000;
        } else if entry.title_lower.starts_with(&q) {
            score = 650;
        } else if entry.title_lower.contains(&q) {
            score = 420;
        } else if entry.keywords_lower.contains(&q) {
            score = 260;
        } else if tokens.len() > 1
            && tokens
                .iter()
                .all(|t| entry.title_lower.contains(t) || entry.keywords_lower.contains(t))
        {
            score = 230;
        } else if is_subsequence(&q, &entry.title_lower) && q.chars().count() >= 2 {
            score = 150;
        }

        if score > 0 {
            hits.push(SearchResult {
                title: entry.title.clone(),
                subtitle: entry.subtitle.clone(),
                kind: entry.kind,
                action: entry.action.clone(),
                icon_path: entry.icon_path.clone(),
                pixels_256: None,
                score: score + entry.base_boost,
            });
        }
    }
    hits
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut h_iter = haystack.chars();
    for nc in needle.chars() {
        if !h_iter.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}

fn add_direct_command_hits(out: &mut Vec<SearchResult>, q: &str) {
    // 1. Direct filesystem path (e.g., C:\..., D:\...)
    let p = Path::new(q);
    if (q.len() >= 3 && q.as_bytes()[1] == b':') && p.exists() {
        out.push(SearchResult {
            title: format!("打开路径 {}", q),
            subtitle: if p.is_dir() {
                "本地文件夹".to_string()
            } else {
                "本地文件".to_string()
            },
            kind: if p.is_dir() {
                SearchKind::Folder
            } else {
                SearchKind::File
            },
            action: SearchAction::LaunchShellPath(q.to_string()),
            icon_path: q.to_string(),
            pixels_256: None,
            score: 1400,
        });
    }

    // 2. Direct URL (https://..., http://..., www....)
    let lower = q.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
        let url = if lower.starts_with("www.") {
            format!("https://{}", q)
        } else {
            q.to_string()
        };
        out.push(SearchResult {
            title: format!("访问网址 {}", url),
            subtitle: "使用默认浏览器打开".to_string(),
            kind: SearchKind::Command,
            action: SearchAction::LaunchShellPath(url),
            icon_path: String::new(),
            pixels_256: None,
            score: 1350,
        });
    }

    // 3. Explicit shell command prefix `>cmd`
    if let Some(cmd) = q.strip_prefix('>').map(str::trim).filter(|s| !s.is_empty()) {
        out.push(SearchResult {
            title: format!("运行命令: {}", cmd),
            subtitle: "通过 PowerShell 执行命令".to_string(),
            kind: SearchKind::Command,
            action: SearchAction::LaunchCmd(
                "powershell.exe".to_string(),
                Some(format!("-NoExit -Command {}", cmd)),
            ),
            icon_path: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
            pixels_256: None,
            score: 1450,
        });
    }
}

fn sort_and_dedup(hits: &mut Vec<SearchResult>) {
    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    let mut seen = HashSet::new();
    hits.retain(|h| {
        let key = format!("{}|{:?}", h.title.to_ascii_lowercase(), h.kind);
        seen.insert(key)
    });
}

// ============================================================================
// Instant Math Calculator
// ============================================================================

fn try_eval_calculator(raw: &str) -> Option<SearchResult> {
    let normalized = raw
        .replace('×', "*")
        .replace('÷', "/")
        .replace('（', "(")
        .replace('）', ")")
        .replace(' ', "");
    let has_digit = normalized.chars().any(|c| c.is_ascii_digit());
    let has_op = normalized
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '%'));
    if !has_digit || !has_op {
        return None;
    }
    if !normalized
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | '*' | '/' | '^' | '%' | '(' | ')'))
    {
        return None;
    }

    let bytes = normalized.as_bytes();
    let mut pos = 0usize;
    let val = parse_expr(bytes, &mut pos)?;
    if pos != bytes.len() || !val.is_finite() {
        return None;
    }

    let formatted = if (val - val.round()).abs() < 1e-9 && val.abs() < 1e15 {
        format!("{}", val.round() as i64)
    } else {
        let s = format!("{:.6}", val);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };

    Some(SearchResult {
        title: format!("= {}", formatted),
        subtitle: format!("计算结果 ({}) · 按 Enter 复制到剪贴板", raw.trim()),
        kind: SearchKind::Calculator,
        action: SearchAction::CopyText(formatted),
        icon_path: r"C:\Windows\System32\calc.exe".to_string(),
        pixels_256: None,
        score: 1500,
    })
}

fn parse_expr(s: &[u8], pos: &mut usize) -> Option<f64> {
    let mut lhs = parse_term(s, pos)?;
    while *pos < s.len() {
        match s[*pos] {
            b'+' => {
                *pos += 1;
                lhs += parse_term(s, pos)?;
            }
            b'-' => {
                *pos += 1;
                lhs -= parse_term(s, pos)?;
            }
            _ => break,
        }
    }
    Some(lhs)
}

fn parse_term(s: &[u8], pos: &mut usize) -> Option<f64> {
    let mut lhs = parse_power(s, pos)?;
    while *pos < s.len() {
        match s[*pos] {
            b'*' => {
                *pos += 1;
                lhs *= parse_power(s, pos)?;
            }
            b'/' => {
                *pos += 1;
                let rhs = parse_power(s, pos)?;
                if rhs.abs() < 1e-15 {
                    return None;
                }
                lhs /= rhs;
            }
            b'%' => {
                *pos += 1;
                let rhs = parse_power(s, pos)?;
                if rhs.abs() < 1e-15 {
                    return None;
                }
                lhs %= rhs;
            }
            _ => break,
        }
    }
    Some(lhs)
}

fn parse_power(s: &[u8], pos: &mut usize) -> Option<f64> {
    let base = parse_unary(s, pos)?;
    if *pos < s.len() && s[*pos] == b'^' {
        *pos += 1;
        let exp = parse_power(s, pos)?;
        Some(base.powf(exp))
    } else {
        Some(base)
    }
}

fn parse_unary(s: &[u8], pos: &mut usize) -> Option<f64> {
    if *pos < s.len() {
        if s[*pos] == b'-' {
            *pos += 1;
            return Some(-parse_unary(s, pos)?);
        }
        if s[*pos] == b'+' {
            *pos += 1;
            return parse_unary(s, pos);
        }
    }
    parse_primary(s, pos)
}

fn parse_primary(s: &[u8], pos: &mut usize) -> Option<f64> {
    if *pos >= s.len() {
        return None;
    }
    if s[*pos] == b'(' {
        *pos += 1;
        let val = parse_expr(s, pos)?;
        if *pos < s.len() && s[*pos] == b')' {
            *pos += 1;
            return Some(val);
        }
        return None;
    }
    let start = *pos;
    let mut dots = 0;
    while *pos < s.len() && (s[*pos].is_ascii_digit() || s[*pos] == b'.') {
        if s[*pos] == b'.' {
            dots += 1;
            if dots > 1 {
                return None;
            }
        }
        *pos += 1;
    }
    if *pos == start {
        return None;
    }
    std::str::from_utf8(&s[start..*pos]).ok()?.parse::<f64>().ok()
}
