//! Smart IME helper for Windows (Rust implementation).
//!
//! Launched by the OpenIDEA plugin as `smart-ime-helper.exe SWITCH EN|ZH|TOGGLE`.
//! It only acts while the foreground window belongs to OpenIDEA, so another
//! application's input method is never touched.
//!
//! Two channels are used, because Chinese IME users often have no separate
//! English keyboard layout installed:
//!   1. IMM32 on the focused child window (WebView2's editor) via
//!      WM_IME_CONTROL and ImmSetOpenStatus/ImmSetConversionStatus.
//!   2. A Shift key tap as a fallback for IMEs that only honor their own
//!      Chinese/English toggle shortcut.
//!
//! If an English keyboard layout is installed, the helper switches to it with
//! WM_INPUTLANGCHANGEREQUEST (falling back to Win+Space) for the English target.
//! WebView2's focused child window and the top-level Tauri window can be on
//! different threads with different keyboard layouts, so layout checks and
//! readback follow the focused child window's thread.
//!
//! Commands (one per line or as positional arguments):
//!   PING | STATUS | DIAG | SET_HOST <name> | QUIT
//!   SWITCH EN|ZH|TOGGLE [default|shift|control|capslock|ctrlspace]
//! Option: --host <executable-name-substring> (default: openidea).
//!
//! No external crates: only the Windows system DLLs user32, imm32 (loaded at
//! runtime) and kernel32 are used.

#[cfg(not(windows))]
fn main() {
    eprintln!("smart-ime-helper is only supported on Windows");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(windows)]
mod app {
    use core::ffi::c_void;
    use std::env;
    use std::ffi::OsString;
    use std::io::{self, BufRead, Write};
    use std::os::windows::ffi::OsStringExt;
    use std::path::Path;
    use std::sync::{LazyLock, Mutex, OnceLock};
    use std::thread;
    use std::time::Duration;

    const WM_INPUTLANGCHANGEREQUEST: u32 = 0x0050;
    const WM_IME_CONTROL: u32 = 0x0283;
    const IMC_GETCONVERSIONMODE: usize = 0x0001;
    const IMC_SETCONVERSIONMODE: usize = 0x0002;
    const IMC_GETOPENSTATUS: usize = 0x0005;
    const IMC_SETOPENSTATUS: usize = 0x0006;

    const IME_CMODE_ALPHANUMERIC: u32 = 0x0000;
    const IME_CMODE_NATIVE: u32 = 0x0001;
    const IME_CMODE_LANGUAGE: u32 = 0x0003;

    const LANG_CHINESE: u32 = 0x0004;
    const LANG_ENGLISH: u32 = 0x0009;

    const VK_SHIFT: i32 = 0x10;
    const VK_CONTROL: i32 = 0x11;
    const VK_CAPITAL: i32 = 0x14;
    const VK_LSHIFT: i32 = 0xA0;
    const VK_LCONTROL: i32 = 0xA2;
    const VK_MENU: i32 = 0x12;
    const VK_LWIN: i32 = 0x5B;
    const VK_SPACE: u8 = 0x20;
    const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    static HOST_FILTER: LazyLock<Mutex<String>> =
        LazyLock::new(|| Mutex::new("openidea".to_owned()));

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SwitchKey {
        Default,
        Shift,
        Control,
        CapsLock,
        CtrlSpace,
    }

    impl SwitchKey {
        fn parse(value: &str) -> Option<Self> {
            match value.trim().to_ascii_lowercase().as_str() {
                "default" => Some(Self::Default),
                "shift" => Some(Self::Shift),
                "control" | "ctrl" => Some(Self::Control),
                "capslock" | "caps" => Some(Self::CapsLock),
                "ctrlspace" | "ctrl+space" | "controlspace" => Some(Self::CtrlSpace),
                _ => None,
            }
        }

        fn effective(self) -> Self {
            if self == Self::Default {
                Self::Shift
            } else {
                self
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ActiveIme {
        Other,
        IFlytek,
        MicrosoftPinyin,
        Sogou,
        WeType,
    }

    impl ActiveIme {
        fn name(self) -> &'static str {
            match self {
                Self::Other => "other",
                Self::IFlytek => "iflytek",
                Self::MicrosoftPinyin => "mspinyin",
                Self::Sogou => "sogou",
                Self::WeType => "wetype",
            }
        }
    }

    type Hwnd = *mut c_void;
    type Hkl = *mut c_void;
    type Himc = *mut c_void;

    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct GuiThreadInfo {
        cb_size: u32,
        flags: u32,
        hwnd_active: Hwnd,
        hwnd_focus: Hwnd,
        hwnd_capture: Hwnd,
        hwnd_menu_owner: Hwnd,
        hwnd_move_size: Hwnd,
        hwnd_caret: Hwnd,
        rc_caret: Rect,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        #[link_name = "GetForegroundWindow"]
        fn get_foreground_window() -> Hwnd;
        #[link_name = "GetWindowThreadProcessId"]
        fn get_window_thread_process_id(hwnd: Hwnd, pid: *mut u32) -> u32;
        #[link_name = "GetGUIThreadInfo"]
        fn get_gui_thread_info(thread: u32, info: *mut GuiThreadInfo) -> i32;
        #[link_name = "AttachThreadInput"]
        fn attach_thread_input(attach: u32, attach_to: u32, attach_flag: i32) -> i32;
        #[link_name = "GetFocus"]
        fn get_focus() -> Hwnd;
        #[link_name = "SendMessageW"]
        fn send_message_w(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        #[link_name = "PostMessageW"]
        fn post_message_w(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
        #[link_name = "GetClassNameW"]
        fn get_class_name_w(hwnd: Hwnd, class_name: *mut u16, max_count: i32) -> i32;
        #[link_name = "GetWindowTextW"]
        fn get_window_text_w(hwnd: Hwnd, title: *mut u16, max_count: i32) -> i32;
        #[link_name = "IsWindowVisible"]
        fn is_window_visible(hwnd: Hwnd) -> i32;
        #[link_name = "EnumWindows"]
        fn enum_windows(
            callback: Option<unsafe extern "system" fn(Hwnd, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        #[link_name = "EnumChildWindows"]
        fn enum_child_windows(
            parent: Hwnd,
            callback: Option<unsafe extern "system" fn(Hwnd, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        #[link_name = "SetFocus"]
        fn set_focus(hwnd: Hwnd) -> Hwnd;
        #[link_name = "GetAsyncKeyState"]
        fn get_async_key_state(vk: i32) -> i16;
        #[link_name = "keybd_event"]
        fn keybd_event(vk: u8, scan: u8, flags: u32, extra_info: usize);
        #[link_name = "GetKeyboardLayout"]
        fn get_keyboard_layout(thread: u32) -> Hkl;
        #[link_name = "GetKeyboardLayoutList"]
        fn get_keyboard_layout_list(n_buff: i32, list: *mut Hkl) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetCurrentThreadId"]
        fn get_current_thread_id() -> u32;
        #[link_name = "OpenProcess"]
        fn open_process(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        #[link_name = "CloseHandle"]
        fn close_handle(handle: *mut c_void) -> i32;
        #[link_name = "QueryFullProcessImageNameW"]
        fn query_full_process_image_name_w(
            process: *mut c_void,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
        #[link_name = "LoadLibraryW"]
        fn load_library_w(name: *const u16) -> *mut c_void;
        #[link_name = "GetProcAddress"]
        fn get_proc_address(module: *mut c_void, name: *const u8) -> *const c_void;
    }

    // Rust's self-contained MinGW sysroot does not ship libimm32.a, so resolve
    // IMM32's entry points at runtime. imm32.dll is part of every supported
    // Windows version.
    struct Imm32 {
        get_default_ime_wnd: unsafe extern "system" fn(Hwnd) -> Hwnd,
        get_context: unsafe extern "system" fn(Hwnd) -> Himc,
        release_context: unsafe extern "system" fn(Hwnd, Himc) -> i32,
        get_open_status: unsafe extern "system" fn(Himc) -> i32,
        set_open_status: unsafe extern "system" fn(Himc, i32) -> i32,
        get_conversion_status: unsafe extern "system" fn(Himc, *mut u32, *mut u32) -> i32,
        set_conversion_status: unsafe extern "system" fn(Himc, u32, u32) -> i32,
    }

    fn imm32() -> &'static Imm32 {
        static API: OnceLock<Imm32> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let dll: Vec<u16> = "imm32.dll\0".encode_utf16().collect();
            let module = load_library_w(dll.as_ptr());
            assert!(!module.is_null(), "smart-ime-helper: cannot load imm32.dll");
            Imm32 {
                get_default_ime_wnd: load_proc(module, b"ImmGetDefaultIMEWnd\0"),
                get_context: load_proc(module, b"ImmGetContext\0"),
                release_context: load_proc(module, b"ImmReleaseContext\0"),
                get_open_status: load_proc(module, b"ImmGetOpenStatus\0"),
                set_open_status: load_proc(module, b"ImmSetOpenStatus\0"),
                get_conversion_status: load_proc(module, b"ImmGetConversionStatus\0"),
                set_conversion_status: load_proc(module, b"ImmSetConversionStatus\0"),
            }
        })
    }

    unsafe fn load_proc<T: Copy>(module: *mut c_void, name: &'static [u8]) -> T {
        let address = unsafe { get_proc_address(module, name.as_ptr()) };
        assert!(
            !address.is_null(),
            "smart-ime-helper: IMM32 entry point is missing"
        );
        unsafe { std::mem::transmute_copy(&address) }
    }

    fn imm_get_default_ime_wnd(hwnd: Hwnd) -> Hwnd {
        unsafe { (imm32().get_default_ime_wnd)(hwnd) }
    }

    fn imm_get_context(hwnd: Hwnd) -> Himc {
        unsafe { (imm32().get_context)(hwnd) }
    }

    fn imm_release_context(hwnd: Hwnd, himc: Himc) -> i32 {
        unsafe { (imm32().release_context)(hwnd, himc) }
    }

    fn imm_get_open_status(himc: Himc) -> i32 {
        unsafe { (imm32().get_open_status)(himc) }
    }

    fn imm_set_open_status(himc: Himc, open: i32) -> i32 {
        unsafe { (imm32().set_open_status)(himc, open) }
    }

    fn imm_get_conversion_status(himc: Himc, conversion: *mut u32, sentence: *mut u32) -> i32 {
        unsafe { (imm32().get_conversion_status)(himc, conversion, sentence) }
    }

    fn imm_set_conversion_status(himc: Himc, conversion: u32, sentence: u32) -> i32 {
        unsafe { (imm32().set_conversion_status)(himc, conversion, sentence) }
    }

    fn process_exe_name(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let handle = open_process(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return String::new();
            }
            let mut buffer = vec![0u16; 1024];
            let mut size = buffer.len() as u32;
            let ok = query_full_process_image_name_w(handle, 0, buffer.as_mut_ptr(), &mut size);
            close_handle(handle);
            if ok == 0 || size == 0 {
                return String::new();
            }
            let path = OsString::from_wide(&buffer[..size as usize]);
            Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        }
    }

    fn window_class(hwnd: Hwnd) -> String {
        let mut buffer = [0u16; 256];
        let n = unsafe { get_class_name_w(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        if n > 0 {
            String::from_utf16_lossy(&buffer[..n as usize])
        } else {
            "?".to_owned()
        }
    }

    fn window_title(hwnd: Hwnd) -> String {
        let mut buffer = [0u16; 512];
        let n = unsafe { get_window_text_w(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        if n > 0 {
            String::from_utf16_lossy(&buffer[..n as usize])
        } else {
            String::new()
        }
    }

    fn is_settings_window(hwnd: Hwnd) -> bool {
        let title = window_title(hwnd).trim().to_lowercase();
        title == "settings"
            || title.starts_with("settings ")
            || title.starts_with("settings-")
            || title.starts_with("设置")
    }

    struct MainWindowSearch {
        pid: u32,
        skip: Hwnd,
        found: Hwnd,
    }

    unsafe extern "system" fn find_main_window(hwnd: Hwnd, lparam: isize) -> i32 {
        let search = unsafe { &mut *(lparam as *mut MainWindowSearch) };
        if hwnd == search.skip || unsafe { is_window_visible(hwnd) } == 0 {
            return 1;
        }
        let mut pid = 0u32;
        unsafe {
            get_window_thread_process_id(hwnd, &mut pid);
        }
        if pid != search.pid || is_settings_window(hwnd) {
            return 1;
        }
        if !window_class(hwnd).to_lowercase().contains("tauri") {
            return 1;
        }
        search.found = hwnd;
        0
    }

    /// The Settings window is a separate Tauri window. Switching its IME context
    /// does not change the project editor, so resolve the most recently active
    /// main window of the same OpenIDEA process when Settings is in front.
    fn resolve_target_window(fg: Hwnd, fg_thread: u32) -> (Hwnd, u32) {
        if !is_settings_window(fg) {
            return (fg, fg_thread);
        }
        let mut pid = 0u32;
        unsafe {
            get_window_thread_process_id(fg, &mut pid);
        }
        if pid == 0 {
            return (fg, fg_thread);
        }
        let mut search = MainWindowSearch {
            pid,
            skip: fg,
            found: std::ptr::null_mut(),
        };
        unsafe {
            enum_windows(
                Some(find_main_window),
                &mut search as *mut MainWindowSearch as isize,
            );
        }
        if search.found.is_null() {
            return (fg, fg_thread);
        }
        let thread = window_thread(search.found);
        (search.found, if thread != 0 { thread } else { fg_thread })
    }

    struct FocusRestore {
        thread_id: u32,
        previous: Hwnd,
        attached: bool,
    }

    impl Drop for FocusRestore {
        fn drop(&mut self) {
            unsafe {
                if !self.previous.is_null() {
                    set_focus(self.previous);
                }
                if self.attached {
                    attach_thread_input(get_current_thread_id(), self.thread_id, 0);
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Redirect keyboard focus to the project WebView while Settings stays the
    /// foreground window. Both Tauri windows share the WebView2 process/thread,
    /// so shortcuts can be delivered to the project editor without activating
    /// (and visibly hiding/reopening) the Settings window.
    fn focus_project_webview(target_child: Hwnd, foreground: Hwnd) -> Option<FocusRestore> {
        let thread_id = window_thread(target_child);
        if thread_id == 0 || target_child.is_null() {
            return None;
        }
        let previous = target_windows_background(foreground)
            .into_iter()
            .next()
            .unwrap_or(foreground);
        let current = unsafe { get_current_thread_id() };
        let attached = if thread_id != current {
            (unsafe { attach_thread_input(current, thread_id, 1) }) != 0
        } else {
            false
        };
        unsafe {
            set_focus(target_child);
        }
        if (unsafe { get_focus() }) != target_child {
            if attached {
                unsafe {
                    attach_thread_input(current, thread_id, 0);
                }
            }
            return None;
        }
        Some(FocusRestore {
            thread_id,
            previous,
            attached,
        })
    }

    fn foreground_matches_target(fg: Hwnd) -> bool {
        match ensure_host_foreground() {
            Ok((foreground, foreground_thread)) => {
                resolve_target_window(foreground, foreground_thread).0 == fg
            }
            Err(_) => false,
        }
    }

    fn valid_host_filter(value: &str) -> bool {
        if value.is_empty() || value == "*" || value.len() > 64 {
            return false;
        }
        value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    fn ensure_host_foreground() -> Result<(Hwnd, u32), String> {
        let fg = unsafe { get_foreground_window() };
        if fg.is_null() {
            return Err("SKIP NO_FG".to_owned());
        }
        let mut pid = 0u32;
        let fg_thread = unsafe { get_window_thread_process_id(fg, &mut pid) };
        if pid == 0 {
            return Err("SKIP NO_PID".to_owned());
        }
        let filter = {
            let guard = HOST_FILTER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if valid_host_filter(&guard) {
                guard.clone()
            } else {
                "openidea".to_owned()
            }
        };
        let exe = process_exe_name(pid);
        if exe.is_empty() || !exe.to_lowercase().contains(&filter.to_lowercase()) {
            return Err(format!(
                "SKIP NOT_HOST {}",
                if exe.is_empty() { "?" } else { &exe }
            ));
        }
        Ok((fg, fg_thread))
    }

    fn add_unique(list: &mut Vec<Hwnd>, hwnd: Hwnd) {
        if !hwnd.is_null() && !list.contains(&hwnd) {
            list.push(hwnd);
        }
    }

    fn target_windows(fg: Hwnd, fg_thread: u32) -> Vec<Hwnd> {
        let mut list = Vec::with_capacity(4);
        // The focused webview child is the window that actually owns the IME
        // context; collect it first and keep the top-level as fallback.
        unsafe {
            let mut info: GuiThreadInfo = std::mem::zeroed();
            info.cb_size = std::mem::size_of::<GuiThreadInfo>() as u32;
            if get_gui_thread_info(fg_thread, &mut info) != 0 {
                add_unique(&mut list, info.hwnd_focus);
                add_unique(&mut list, info.hwnd_active);
            }
        }
        let current = unsafe { get_current_thread_id() };
        let mut attached = false;
        if fg_thread != 0 && fg_thread != current {
            attached = unsafe { attach_thread_input(current, fg_thread, 1) } != 0;
        }
        add_unique(&mut list, unsafe { get_focus() });
        if attached {
            unsafe {
                attach_thread_input(current, fg_thread, 0);
            }
        }
        add_unique(&mut list, fg);
        list
    }

    struct WebviewChildSearch {
        list: Vec<Hwnd>,
    }

    unsafe extern "system" fn find_webview_child(hwnd: Hwnd, lparam: isize) -> i32 {
        let search = unsafe { &mut *(lparam as *mut WebviewChildSearch) };
        if unsafe { is_window_visible(hwnd) } == 0 {
            return 1;
        }
        if window_class(hwnd)
            .to_lowercase()
            .contains("chrome_widgetwin_1")
        {
            search.list.push(hwnd);
        }
        1
    }

    /// Window list for a project window that is not currently foreground
    /// (for example while Settings is open). Both Tauri windows can share the
    /// same GUI thread, so GetGUIThreadInfo would return Settings' focused
    /// child; locate the project window's own WebView child instead.
    fn target_windows_background(fg: Hwnd) -> Vec<Hwnd> {
        let mut search = WebviewChildSearch { list: Vec::new() };
        unsafe {
            enum_child_windows(
                fg,
                Some(find_webview_child),
                &mut search as *mut WebviewChildSearch as isize,
            );
        }
        let mut list = Vec::with_capacity(search.list.len() + 1);
        for child in search.list {
            add_unique(&mut list, child);
        }
        add_unique(&mut list, fg);
        list
    }

    fn target_windows_for(fg: Hwnd, fg_thread: u32, foreground: Hwnd) -> Vec<Hwnd> {
        if fg == foreground {
            target_windows(fg, fg_thread)
        } else {
            target_windows_background(fg)
        }
    }

    fn with_thread_attached<T>(hwnd: Hwnd, action: impl FnOnce() -> T) -> T {
        let mut pid = 0u32;
        let tid = unsafe { get_window_thread_process_id(hwnd, &mut pid) };
        let current = unsafe { get_current_thread_id() };
        let mut attached = false;
        if tid != 0 && tid != current {
            attached = unsafe { attach_thread_input(current, tid, 1) } != 0;
        }
        let result = action();
        if attached {
            unsafe {
                attach_thread_input(current, tid, 0);
            }
        }
        result
    }

    fn hkl_low(hkl: Hkl) -> u32 {
        (hkl as usize & 0xFFFF_FFFF) as u32
    }

    fn primary_language(hkl: Hkl) -> u32 {
        let language_id = (hkl_low(hkl) & 0xFFFF) as u16;
        u32::from(language_id & 0x03FF)
    }

    fn format_hkl(hkl: Hkl) -> String {
        format!("{:08X}", hkl_low(hkl))
    }

    fn current_layout(thread: u32) -> Hkl {
        unsafe { get_keyboard_layout(thread) }
    }

    fn window_thread(hwnd: Hwnd) -> u32 {
        let mut pid = 0u32;
        unsafe { get_window_thread_process_id(hwnd, &mut pid) }
    }

    /// The keyboard layout attached to the window that owns focus.
    ///
    /// WebView2's focused child window runs on a different thread than the
    /// top-level Tauri window. Their layouts can diverge: the top-level thread
    /// may still report US while the editor is actually typing with a Chinese
    /// layout (or the reverse). Layout checks and readback must use the
    /// focused child's thread, not the foreground top-level window's thread.
    fn active_layout(fg: Hwnd, fg_thread: u32, windows: &[Hwnd]) -> (Hwnd, Hkl) {
        let hwnd = windows.first().copied().unwrap_or(fg);
        let thread = window_thread(hwnd);
        let layout = if thread != 0 {
            current_layout(thread)
        } else {
            current_layout(fg_thread)
        };
        (hwnd, layout)
    }

    fn installed_layouts() -> Vec<Hkl> {
        let count = unsafe { get_keyboard_layout_list(0, std::ptr::null_mut()) };
        if count <= 0 {
            return Vec::new();
        }
        let mut buffer = vec![std::ptr::null_mut::<c_void>(); count as usize];
        let written = unsafe { get_keyboard_layout_list(count, buffer.as_mut_ptr()) };
        buffer
            .into_iter()
            .take(written.max(0) as usize)
            .filter(|hkl| !hkl.is_null())
            .collect()
    }

    fn find_layout(layouts: &[Hkl], primary: u32) -> Hkl {
        layouts
            .iter()
            .copied()
            .find(|hkl| primary_language(*hkl) == primary)
            .unwrap_or(std::ptr::null_mut())
    }

    fn state_name(state: i32) -> &'static str {
        match state {
            1 => "ZH",
            0 => "EN",
            _ => "UNKNOWN",
        }
    }

    // -1 unknown, 0 English/alphanumeric, 1 Chinese/native.
    fn read_window_ime_state(hwnd: Hwnd, iflytek: bool) -> i32 {
        // A non-Chinese keyboard layout (for example the US layout) means
        // English regardless of any stale IME context left on the window.
        // WebView2 can keep an old conversion mode after its layout changes,
        // so reading that state alone would report ZH while the user types
        // with the US layout.
        let thread = window_thread(hwnd);
        if thread != 0 {
            let layout = current_layout(thread);
            if !layout.is_null() && primary_language(layout) != LANG_CHINESE {
                return 0;
            }
        }
        with_thread_attached(hwnd, || unsafe {
            // iFlytek does not follow the standard IMM32 contract: its
            // OPENSTATUS is 2 in Chinese mode and 1 in English mode, while
            // CONVERSIONMODE keeps the NATIVE bit in both modes. Treat the
            // OPENSTATUS bit 0x2 as Chinese so a real Shift toggle can be read
            // back correctly.
            if iflytek {
                let ime_wnd = imm_get_default_ime_wnd(hwnd);
                if !ime_wnd.is_null() {
                    let open = send_message_w(ime_wnd, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0);
                    return i32::from((open & 2) != 0);
                }
                let himc = imm_get_context(hwnd);
                if !himc.is_null() {
                    let open = imm_get_open_status(himc);
                    imm_release_context(hwnd, himc);
                    return i32::from((open & 2) != 0);
                }
                return -1;
            }

            let himc = imm_get_context(hwnd);
            if !himc.is_null() {
                let open = imm_get_open_status(himc) != 0;
                let mut conversion = 0u32;
                let mut sentence = 0u32;
                let got_conversion =
                    imm_get_conversion_status(himc, &mut conversion, &mut sentence) != 0;
                imm_release_context(hwnd, himc);
                if got_conversion {
                    // Native mode wins when the two flags disagree; some
                    // Chinese IMEs keep the IME open in English mode.
                    if conversion & IME_CMODE_NATIVE != 0 {
                        return 1;
                    }
                    if (conversion & IME_CMODE_LANGUAGE) == IME_CMODE_ALPHANUMERIC && !open {
                        return 0;
                    }
                    // open && alphanumeric: most Pinyin IMEs mean English mode
                    // here, so report English rather than guessing.
                    return 0;
                }
                return if open { 1 } else { 0 };
            }

            let ime_wnd = imm_get_default_ime_wnd(hwnd);
            if !ime_wnd.is_null() {
                let open = send_message_w(ime_wnd, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0) != 0;
                let conversion =
                    send_message_w(ime_wnd, WM_IME_CONTROL, IMC_GETCONVERSIONMODE, 0) as i32;
                if conversion & IME_CMODE_NATIVE as i32 != 0 {
                    return 1;
                }
                if conversion == IME_CMODE_ALPHANUMERIC as i32 && !open {
                    return 0;
                }
                return 0;
            }
            -1
        })
    }

    fn read_ime_state(windows: &[Hwnd], iflytek: bool) -> (i32, Option<Hwnd>) {
        for hwnd in windows {
            let state = read_window_ime_state(*hwnd, iflytek);
            if state >= 0 {
                return (state, Some(*hwnd));
            }
        }
        (-1, None)
    }

    fn apply_ime_state(hwnd: Hwnd, chinese: bool) {
        with_thread_attached(hwnd, || unsafe {
            let ime_wnd = imm_get_default_ime_wnd(hwnd);
            if !ime_wnd.is_null() {
                let open_value = usize::from(chinese);
                let conversion_value = if chinese {
                    IME_CMODE_NATIVE
                } else {
                    IME_CMODE_ALPHANUMERIC
                } as usize;
                if chinese {
                    send_message_w(
                        ime_wnd,
                        WM_IME_CONTROL,
                        IMC_SETCONVERSIONMODE,
                        conversion_value as isize,
                    );
                    send_message_w(
                        ime_wnd,
                        WM_IME_CONTROL,
                        IMC_SETOPENSTATUS,
                        open_value as isize,
                    );
                } else {
                    send_message_w(
                        ime_wnd,
                        WM_IME_CONTROL,
                        IMC_SETOPENSTATUS,
                        open_value as isize,
                    );
                    send_message_w(
                        ime_wnd,
                        WM_IME_CONTROL,
                        IMC_SETCONVERSIONMODE,
                        conversion_value as isize,
                    );
                }
            }

            let himc = imm_get_context(hwnd);
            if !himc.is_null() {
                let mut conversion = 0u32;
                let mut sentence = 0u32;
                let conversion =
                    if imm_get_conversion_status(himc, &mut conversion, &mut sentence) != 0 {
                        (conversion & !IME_CMODE_LANGUAGE)
                            | if chinese {
                                IME_CMODE_NATIVE
                            } else {
                                IME_CMODE_ALPHANUMERIC
                            }
                    } else {
                        sentence = 0;
                        if chinese {
                            IME_CMODE_NATIVE
                        } else {
                            IME_CMODE_ALPHANUMERIC
                        }
                    };
                if chinese {
                    imm_set_conversion_status(himc, conversion, sentence);
                    imm_set_open_status(himc, 1);
                } else {
                    imm_set_open_status(himc, 0);
                    imm_set_conversion_status(himc, conversion, sentence);
                }
                imm_release_context(hwnd, himc);
            }
        });
    }

    fn physical_modifier_down() -> bool {
        let down = |vk: i32| -> bool { (unsafe { get_async_key_state(vk) } as u16 & 0x8000) != 0 };
        down(VK_SHIFT) || down(VK_CONTROL) || down(VK_MENU) || down(VK_LWIN)
    }

    fn tap_key(vk: u8, scan: u8, extended: bool) -> bool {
        let down = if extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
        let up = down | KEYEVENTF_KEYUP;
        unsafe {
            keybd_event(vk, scan, down, 0);
        }
        thread::sleep(Duration::from_millis(18));
        unsafe {
            keybd_event(vk, scan, up, 0);
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn try_set_chinese_mode(
        chinese: bool,
        switch_key: SwitchKey,
        active_ime: ActiveIme,
        force_imm: bool,
        fg: Hwnd,
        fg_thread: u32,
        windows: &[Hwnd],
        detail: &mut String,
    ) -> bool {
        let desired = i32::from(chinese);
        let iflytek = active_ime == ActiveIme::IFlytek;
        let (current, _) = read_ime_state(windows, iflytek);
        if current == desired {
            return true;
        }

        // Microsoft Pinyin ignores synthetic Shift/Control key taps, but it
        // honors IMM32 conversion state directly. Using IMM here makes every
        // switching-method option work for it and avoids injecting a useless
        // Shift that OpenIDEA could mistake for a double-Shift gesture.
        if force_imm || active_ime == ActiveIme::MicrosoftPinyin {
            for hwnd in windows {
                apply_ime_state(*hwnd, chinese);
            }
            let (current, _) = wait_for_mode(windows, iflytek, desired, 300);
            if current == desired {
                return true;
            }
            *detail = format!("IME mode stayed {}", state_name(current));
            return false;
        }

        // Always try the configured Chinese/English shortcut first. This stays
        // on the Chinese keyboard layout and matches how IMEs (notably
        // iFlytek) expect their input state to be toggled.
        let key = switch_key.effective();
        if try_toggle_with_key(key, chinese, iflytek, fg, fg_thread, windows, detail) {
            return true;
        }
        if iflytek || !detail.starts_with("IME mode stayed") {
            return false;
        }

        // Fallback for other IMEs that do not honor the selected shortcut.
        for hwnd in windows {
            apply_ime_state(*hwnd, chinese);
        }
        let (current, _) = wait_for_mode(windows, iflytek, desired, 300);
        if current == desired {
            return true;
        }
        *detail = format!("IME mode stayed {}", state_name(current));
        false
    }

    fn wait_for_mode(
        windows: &[Hwnd],
        iflytek: bool,
        desired: i32,
        timeout_ms: u64,
    ) -> (i32, Option<Hwnd>) {
        let mut last = read_ime_state(windows, iflytek);
        if last.0 == desired {
            return last;
        }
        let mut waited = 0u64;
        while waited < timeout_ms {
            thread::sleep(Duration::from_millis(15));
            waited += 15;
            last = read_ime_state(windows, iflytek);
            if last.0 == desired {
                return last;
            }
        }
        last
    }

    fn try_toggle_with_key(
        key: SwitchKey,
        chinese: bool,
        iflytek: bool,
        fg: Hwnd,
        fg_thread: u32,
        windows: &[Hwnd],
        detail: &mut String,
    ) -> bool {
        let desired = i32::from(chinese);
        if primary_language(active_layout(fg, fg_thread, windows).1) != LANG_CHINESE {
            *detail = "layout is not Chinese".to_owned();
            return false;
        }
        if physical_modifier_down() {
            *detail = "a modifier key is held".to_owned();
            return false;
        }
        // Re-check the foreground window immediately before injecting input.
        if !foreground_matches_target(fg) {
            *detail = "foreground changed".to_owned();
            return false;
        }
        match key {
            SwitchKey::Shift | SwitchKey::Default => {
                // Use the left-specific virtual key. iFlytek records focus on
                // the physical Shift key and ignores the generic VK_SHIFT
                // injected through keybd_event.
                tap_key(VK_LSHIFT as u8, 0x2A, false);
            }
            SwitchKey::Control => {
                tap_key(VK_LCONTROL as u8, 0x1D, false);
            }
            SwitchKey::CapsLock => {
                tap_key(VK_CAPITAL as u8, 0x3A, false);
            }
            SwitchKey::CtrlSpace => {
                unsafe {
                    keybd_event(VK_LCONTROL as u8, 0x1D, 0, 0);
                }
                thread::sleep(Duration::from_millis(18));
                tap_key(VK_SPACE, 0x39, false);
                thread::sleep(Duration::from_millis(18));
                unsafe {
                    keybd_event(VK_LCONTROL as u8, 0x1D, KEYEVENTF_KEYUP, 0);
                }
            }
        }
        let (current, _) = wait_for_mode(windows, iflytek, desired, 600);
        if current == desired {
            return true;
        }
        *detail = format!("IME mode stayed {}", state_name(current));
        false
    }

    fn try_switch_layout(
        fg: Hwnd,
        fg_thread: u32,
        windows: &[Hwnd],
        target_hkl: Hkl,
        target_language: u32,
    ) -> bool {
        if target_hkl.is_null() {
            return false;
        }
        if primary_language(active_layout(fg, fg_thread, windows).1) == target_language {
            return true;
        }

        let focus = active_layout(fg, fg_thread, windows).0;
        // Try the focused WebView2 child first. Its thread owns the layout that
        // matches what the user types into. Only fall back to the top-level
        // window if the child ignored the request.
        let mut targets = Vec::with_capacity(2);
        add_unique(&mut targets, focus);
        add_unique(&mut targets, fg);
        for hwnd in targets {
            unsafe {
                post_message_w(hwnd, WM_INPUTLANGCHANGEREQUEST, 0, target_hkl as isize);
            }
            for _ in 0..20 {
                thread::sleep(Duration::from_millis(10));
                if primary_language(active_layout(fg, fg_thread, windows).1) == target_language {
                    return true;
                }
            }
        }

        // Some windows ignore WM_INPUTLANGCHANGEREQUEST. A single Win+Space tap
        // is a fallback, but do not cycle repeatedly: with several Chinese
        // input methods installed each tap changes to another input method and
        // the target may be many taps away. Direct layout activation above is
        // the normal path; cycling here would show several visible switches for
        // one editor transition.
        for _ in 0..1 {
            if primary_language(active_layout(fg, fg_thread, windows).1) == target_language {
                return true;
            }
            if physical_modifier_down() {
                return false;
            }
            if !foreground_matches_target(fg) {
                return false;
            }
            unsafe {
                keybd_event(VK_LWIN as u8, 0x5B, KEYEVENTF_EXTENDEDKEY, 0);
            }
            thread::sleep(Duration::from_millis(15));
            tap_key(VK_SPACE, 0x39, false);
            thread::sleep(Duration::from_millis(15));
            unsafe {
                keybd_event(
                    VK_LWIN as u8,
                    0x5B,
                    KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    0,
                );
            }
            thread::sleep(Duration::from_millis(150));
        }
        primary_language(active_layout(fg, fg_thread, windows).1) == target_language
    }

    fn current_mode_name(fg: Hwnd, fg_thread: u32) -> String {
        let foreground = unsafe { get_foreground_window() };
        let windows = target_windows_for(fg, fg_thread, foreground);
        let iflytek = active_ime() == ActiveIme::IFlytek;
        let (state, _) = read_ime_state(&windows, iflytek);
        if state >= 0 {
            return state_name(state).to_owned();
        }
        let primary = primary_language(active_layout(fg, fg_thread, &windows).1);
        if primary == LANG_ENGLISH {
            "EN".to_owned()
        } else if primary == LANG_CHINESE {
            // Cannot read the IME mode; treat an active Chinese layout as Chinese.
            "ZH".to_owned()
        } else {
            "EN".to_owned()
        }
    }

    fn query_status() -> String {
        match ensure_host_foreground() {
            Err(skip) => skip,
            Ok((fg, fg_thread)) => {
                let (fg, fg_thread) = resolve_target_window(fg, fg_thread);
                format!("OK {}", current_mode_name(fg, fg_thread))
            }
        }
    }

    // --- UI Automation focus detection -------------------------------------
    //
    // The commit message field is a CodeMirror text field outside the regular
    // editor registry, so OpenIDEA does not emit editor-focused/caret events
    // for it. UIA exposes the focused DOM element: the commit field is named
    // "Commit message" / "提交消息", while code editors carry cm-content.
    // Only the classification leaves the helper; names are never logged.

    #[derive(Clone, Copy, PartialEq, Eq)]
    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_CUIAUTOMATION: Guid = Guid {
        data1: 0xff48_dba4,
        data2: 0x60ef,
        data3: 0x4201,
        data4: [0xaa, 0x87, 0x54, 0x10, 0x3e, 0xef, 0x59, 0x4e],
    };
    const IID_IUIAUTOMATION: Guid = Guid {
        data1: 0x30cb_e57d,
        data2: 0xd9d0,
        data3: 0x452a,
        data4: [0xab, 0x13, 0x7a, 0xc5, 0xac, 0x48, 0x25, 0xee],
    };

    // Text Services Framework: the active keyboard input profile tells us
    // whether a third-party IME with non-standard IMM semantics (iFlytek) is
    // the one currently receiving text from the foreground window.
    const CLSID_TF_INPUT_PROCESSOR_PROFILES: Guid = Guid {
        data1: 0x33c5_3a50,
        data2: 0xf456,
        data3: 0x4884,
        data4: [0xb0, 0x49, 0x85, 0xfd, 0x64, 0x3e, 0xcf, 0xed],
    };
    const IID_ITF_INPUT_PROCESSOR_PROFILE_MGR: Guid = Guid {
        data1: 0x71c6_e74c,
        data2: 0x0f28,
        data3: 0x11d8,
        data4: [0xa8, 0x2a, 0x00, 0x06, 0x5b, 0x84, 0x43, 0x5c],
    };
    const GUID_TFCAT_TIP_KEYBOARD: Guid = Guid {
        data1: 0x3474_5c63,
        data2: 0xb2f0,
        data3: 0x4784,
        data4: [0x8b, 0x67, 0x5e, 0x12, 0xc8, 0x70, 0x1a, 0x31],
    };
    const CLSID_IFLYTEK: Guid = Guid {
        data1: 0xb722_b5d7,
        data2: 0x0c4c,
        data3: 0x4933,
        data4: [0xa7, 0xb9, 0xdf, 0x8c, 0x91, 0xf2, 0xc6, 0x43],
    };
    const CLSID_MICROSOFT_PINYIN: Guid = Guid {
        data1: 0x81d4_e9c9,
        data2: 0x1d3b,
        data3: 0x41bc,
        data4: [0x9e, 0x6c, 0x4b, 0x40, 0xbf, 0x79, 0xe3, 0x5e],
    };
    const CLSID_SOGOU: Guid = Guid {
        data1: 0xe7ea_138e,
        data2: 0x69f8,
        data3: 0x11d7,
        data4: [0xa6, 0xea, 0x00, 0x06, 0x5b, 0x84, 0x43, 0x10],
    };
    const CLSID_WETYPE: Guid = Guid {
        data1: 0x8659_8fb9,
        data2: 0x66a2,
        data3: 0x463e,
        data4: [0xb9, 0xc2, 0xae, 0xb9, 0x06, 0xd4, 0x77, 0xad],
    };

    #[repr(C)]
    struct TfInputProcessorProfile {
        dw_profile_type: u32,
        langid: u16,
        clsid: Guid,
        guid_profile: Guid,
        catid: Guid,
        hkl_substitute: *mut c_void,
        dw_caps: u32,
        hkl: *mut c_void,
        dw_flags: u32,
    }

    const TSF_GET_ACTIVE_PROFILE_SLOT: usize = 10;

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const UIA_GET_FOCUSED_ELEMENT_SLOT: usize = 8;
    const UIA_GET_CURRENT_NAME_SLOT: usize = 23;
    const UIA_GET_CURRENT_CLASS_NAME_SLOT: usize = 30;
    const COM_RELEASE_SLOT: usize = 2;

    struct Ole32 {
        co_initialize_ex: unsafe extern "system" fn(*mut c_void, u32) -> i32,
        co_create_instance: unsafe extern "system" fn(
            *const Guid,
            *mut c_void,
            u32,
            *const Guid,
            *mut *mut c_void,
        ) -> i32,
        co_uninitialize: unsafe extern "system" fn(),
        sys_free_string: unsafe extern "system" fn(*mut u16),
    }

    fn ole32() -> Result<&'static Ole32, String> {
        static API: OnceLock<Result<Ole32, String>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let ole32_name: Vec<u16> = "ole32.dll\0".encode_utf16().collect();
            let oleaut_name: Vec<u16> = "oleaut32.dll\0".encode_utf16().collect();
            let ole32_module = load_library_w(ole32_name.as_ptr());
            let oleaut_module = load_library_w(oleaut_name.as_ptr());
            if ole32_module.is_null() || oleaut_module.is_null() {
                return Err("cannot load ole32.dll / oleaut32.dll".to_owned());
            }
            Ok(Ole32 {
                co_initialize_ex: load_proc(ole32_module, b"CoInitializeEx\0"),
                co_create_instance: load_proc(ole32_module, b"CoCreateInstance\0"),
                co_uninitialize: load_proc(ole32_module, b"CoUninitialize\0"),
                sys_free_string: load_proc(oleaut_module, b"SysFreeString\0"),
            })
        })
        .as_ref()
        .map_err(Clone::clone)
    }

    unsafe fn com_slot<T: Copy>(object: *mut c_void, slot: usize) -> T {
        let vtable = unsafe { *(object as *const *const *const c_void) };
        let function = unsafe { *vtable.add(slot) };
        unsafe { std::mem::transmute_copy(&function) }
    }

    unsafe fn com_release(object: *mut c_void) {
        if object.is_null() {
            return;
        }
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            unsafe { com_slot(object, COM_RELEASE_SLOT) };
        unsafe {
            release(object);
        }
    }

    fn active_ime() -> ActiveIme {
        let Ok(ole) = ole32() else {
            return ActiveIme::Other;
        };
        unsafe {
            let init = (ole.co_initialize_ex)(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
            // RPC_E_CHANGED_MODE means COM is already initialized for this
            // thread with a different apartment model; the call can still work.
            if init < 0 && init as u32 != 0x8001_0106 {
                return ActiveIme::Other;
            }
            let mut manager: *mut c_void = std::ptr::null_mut();
            let created = (ole.co_create_instance)(
                &CLSID_TF_INPUT_PROCESSOR_PROFILES,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_ITF_INPUT_PROCESSOR_PROFILE_MGR,
                &mut manager,
            );
            let mut active = ActiveIme::Other;
            if created >= 0 && !manager.is_null() {
                let get_active: unsafe extern "system" fn(
                    *mut c_void,
                    *const Guid,
                    *mut TfInputProcessorProfile,
                ) -> i32 = com_slot(manager, TSF_GET_ACTIVE_PROFILE_SLOT);
                let mut profile: TfInputProcessorProfile = std::mem::zeroed();
                let found = get_active(manager, &GUID_TFCAT_TIP_KEYBOARD, &mut profile);
                if found >= 0 {
                    active = if profile.clsid == CLSID_IFLYTEK {
                        ActiveIme::IFlytek
                    } else if profile.clsid == CLSID_MICROSOFT_PINYIN {
                        ActiveIme::MicrosoftPinyin
                    } else if profile.clsid == CLSID_SOGOU {
                        ActiveIme::Sogou
                    } else if profile.clsid == CLSID_WETYPE {
                        ActiveIme::WeType
                    } else {
                        ActiveIme::Other
                    };
                }
                com_release(manager);
            }
            if init >= 0 {
                (ole.co_uninitialize)();
            }
            active
        }
    }

    fn bstr_to_string(ptr: *mut u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        unsafe {
            // BSTR points just past a 4-byte byte-length prefix.
            let byte_len = *((ptr as *const u8).offset(-4) as *const u32) as usize;
            let units = std::slice::from_raw_parts(ptr, byte_len / 2);
            String::from_utf16_lossy(units)
        }
    }

    fn classify_focus(name: &str, class_name: &str) -> &'static str {
        let name = name.trim().to_lowercase();
        let class_name = class_name.to_lowercase();
        if name.contains("commit message") || name.contains("提交消息") || name.contains("提交信息")
        {
            "COMMIT"
        } else if class_name.contains("cm-content") {
            "EDITOR"
        } else {
            "OTHER"
        }
    }

    fn uia_focus_kind() -> Result<&'static str, String> {
        let ole = ole32()?;
        unsafe {
            let init = (ole.co_initialize_ex)(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
            if init < 0 {
                return Err(format!("CoInitializeEx failed: 0x{:08X}", init as u32));
            }
            let mut automation: *mut c_void = std::ptr::null_mut();
            let created = (ole.co_create_instance)(
                &CLSID_CUIAUTOMATION,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IUIAUTOMATION,
                &mut automation,
            );
            if created < 0 || automation.is_null() {
                (ole.co_uninitialize)();
                return Err(format!(
                    "CoCreateInstance(CUIAutomation) failed: 0x{:08X}",
                    created as u32
                ));
            }

            let get_focused: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
                com_slot(automation, UIA_GET_FOCUSED_ELEMENT_SLOT);
            let mut element: *mut c_void = std::ptr::null_mut();
            let focused = get_focused(automation, &mut element);
            let mut kind = "OTHER";
            if focused >= 0 && !element.is_null() {
                let get_name: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32 =
                    com_slot(element, UIA_GET_CURRENT_NAME_SLOT);
                let get_class: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32 =
                    com_slot(element, UIA_GET_CURRENT_CLASS_NAME_SLOT);
                let mut name_ptr: *mut u16 = std::ptr::null_mut();
                let mut class_ptr: *mut u16 = std::ptr::null_mut();
                let name_result = get_name(element, &mut name_ptr);
                let class_result = get_class(element, &mut class_ptr);
                let name = if name_result >= 0 {
                    bstr_to_string(name_ptr)
                } else {
                    String::new()
                };
                let class_name = if class_result >= 0 {
                    bstr_to_string(class_ptr)
                } else {
                    String::new()
                };
                kind = classify_focus(&name, &class_name);
                if !name_ptr.is_null() {
                    (ole.sys_free_string)(name_ptr);
                }
                if !class_ptr.is_null() {
                    (ole.sys_free_string)(class_ptr);
                }
                com_release(element);
            }
            com_release(automation);
            (ole.co_uninitialize)();
            Ok(kind)
        }
    }

    fn query_focus() -> String {
        match ensure_host_foreground() {
            Err(skip) => skip,
            Ok(_) => match uia_focus_kind() {
                Ok(kind) => format!("OK {kind}"),
                Err(error) => format!("ERR UIA {error}"),
            },
        }
    }

    fn switch_to(target: &str) -> String {
        let mut parts = target.split_whitespace();
        let mode = parts.next().unwrap_or_default().to_uppercase();
        let key_text = parts.next().unwrap_or("default");
        if parts.next().is_some() {
            return format!("ERR BAD_ARGS {target}");
        }
        let switch_key = match SwitchKey::parse(key_text) {
            Some(key) => key,
            None => return format!("ERR UNKNOWN_SWITCH_KEY {key_text}"),
        };
        let mut canonical = match mode.as_str() {
            "EN" | "ENGLISH" | "EN-US" => "EN",
            "ZH" | "CN" | "CHINESE" | "ZH-CN" => "ZH",
            "TOGGLE" | "SWITCH" => "TOGGLE",
            _ => return format!("ERR UNKNOWN_TARGET {target}"),
        };

        let (foreground, foreground_thread) = match ensure_host_foreground() {
            Ok(value) => value,
            Err(skip) => return skip,
        };
        let (fg, fg_thread) = resolve_target_window(foreground, foreground_thread);
        let active = active_ime();
        let iflytek = active == ActiveIme::IFlytek;
        // Settings is a separate Tauri window. Non-iFlytek IMEs use direct IMM
        // control on the resolved project WebView, so the window layout never
        // changes and Settings does not flash. iFlytek needs its shortcut;
        // redirect keyboard focus to the project WebView inside the shared
        // WebView2 thread instead of activating the main window.
        let cross_window = fg != foreground;
        let force_imm = cross_window && active != ActiveIme::IFlytek;
        let mut windows = target_windows_for(fg, fg_thread, foreground);
        let _restore_focus = if cross_window && active == ActiveIme::IFlytek {
            let target_child = windows.first().copied().unwrap_or(fg);
            focus_project_webview(target_child, foreground)
        } else {
            None
        };
        if canonical == "TOGGLE" {
            let (current, _) = read_ime_state(&windows, iflytek);
            canonical = if current == 1 {
                "EN"
            } else if current == 0 {
                "ZH"
            } else if primary_language(active_layout(fg, fg_thread, &windows).1) == LANG_CHINESE {
                "EN"
            } else {
                "ZH"
            };
        }

        let layouts = installed_layouts();
        let want_chinese = canonical == "ZH";

        if want_chinese {
            if primary_language(active_layout(fg, fg_thread, &windows).1) != LANG_CHINESE {
                let chinese_layout = find_layout(&layouts, LANG_CHINESE);
                if chinese_layout.is_null() {
                    return "ERR NO_CHINESE_LAYOUT".to_owned();
                }
                windows = target_windows_for(fg, fg_thread, foreground);
                if !try_switch_layout(fg, fg_thread, &windows, chinese_layout, LANG_CHINESE) {
                    windows = target_windows_for(fg, fg_thread, foreground);
                    return format!(
                        "ERR LAYOUT_SWITCH_FAILED {}",
                        format_hkl(active_layout(fg, fg_thread, &windows).1)
                    );
                }
            }
            thread::sleep(Duration::from_millis(20));
            windows = target_windows_for(fg, fg_thread, foreground);
            let mut detail = String::new();
            if try_set_chinese_mode(
                true,
                switch_key,
                active,
                force_imm,
                fg,
                fg_thread,
                &windows,
                &mut detail,
            ) {
                return "OK ZH".to_owned();
            }
            return format!("ERR MODE_SWITCH_FAILED {detail}");
        }

        // English target: stay on the Chinese keyboard layout and toggle the
        // active Chinese input method into its own English state. Do not switch
        // to the US keyboard layout; Windows would have to cycle through every
        // installed input method on systems with several Chinese IMEs.
        let before = primary_language(active_layout(fg, fg_thread, &windows).1);
        if before == LANG_ENGLISH {
            return "OK EN".to_owned();
        }
        if before == LANG_CHINESE {
            windows = target_windows_for(fg, fg_thread, foreground);
            let mut detail = String::new();
            if try_set_chinese_mode(
                false,
                switch_key,
                active,
                force_imm,
                fg,
                fg_thread,
                &windows,
                &mut detail,
            ) {
                return "OK EN".to_owned();
            }
            return format!("ERR MODE_SWITCH_FAILED {detail}");
        }

        // Current layout is neither Chinese nor English. Try the Chinese layout
        // and use its alphanumeric mode.
        let chinese_layout = find_layout(&layouts, LANG_CHINESE);
        if !chinese_layout.is_null() {
            windows = target_windows_for(fg, fg_thread, foreground);
            if try_switch_layout(fg, fg_thread, &windows, chinese_layout, LANG_CHINESE) {
                windows = target_windows_for(fg, fg_thread, foreground);
                let mut detail = String::new();
                if try_set_chinese_mode(
                    false,
                    switch_key,
                    active,
                    force_imm,
                    fg,
                    fg_thread,
                    &windows,
                    &mut detail,
                ) {
                    return "OK EN".to_owned();
                }
            }
        }
        "ERR NO_ENGLISH_LAYOUT".to_owned()
    }

    fn raw_window_state(hwnd: Hwnd) -> String {
        with_thread_attached(hwnd, || unsafe {
            let himc = imm_get_context(hwnd);
            if !himc.is_null() {
                let open = imm_get_open_status(himc) != 0;
                let mut conversion = 0u32;
                let mut sentence = 0u32;
                let ok = imm_get_conversion_status(himc, &mut conversion, &mut sentence) != 0;
                imm_release_context(hwnd, himc);
                return format!(
                    "himc:open={}:conv={}",
                    if open { "1" } else { "0" },
                    if ok {
                        format!("{conversion:X}")
                    } else {
                        "?".to_owned()
                    }
                );
            }
            let ime_wnd = imm_get_default_ime_wnd(hwnd);
            if !ime_wnd.is_null() {
                let open = send_message_w(ime_wnd, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0);
                let conversion = send_message_w(ime_wnd, WM_IME_CONTROL, IMC_GETCONVERSIONMODE, 0);
                return format!("imewnd:open={open}:conv={conversion:X}");
            }
            "none".to_owned()
        })
    }

    fn diagnostic() -> String {
        let (foreground, foreground_thread) = match ensure_host_foreground() {
            Ok(value) => value,
            Err(skip) => return skip,
        };
        let (fg, fg_thread) = resolve_target_window(foreground, foreground_thread);
        let windows = target_windows_for(fg, fg_thread, foreground);
        let active_hkl = active_layout(fg, fg_thread, &windows).1;
        let active = active_ime();
        let iflytek = active == ActiveIme::IFlytek;
        let mut text = format!(
            "OK DIAG hkl={} top={} layouts=",
            format_hkl(active_hkl),
            format_hkl(current_layout(fg_thread))
        );
        for (index, hkl) in installed_layouts().iter().enumerate() {
            if index > 0 {
                text.push(',');
            }
            text.push_str(&format_hkl(*hkl));
        }
        text.push_str(&format!(" ime={}", active.name()));
        if fg != foreground {
            text.push_str(&format!(
                " fg={} target={}",
                foreground as usize, fg as usize
            ));
        }
        for hwnd in windows {
            let mut pid = 0u32;
            unsafe {
                get_window_thread_process_id(hwnd, &mut pid);
            }
            let state = read_window_ime_state(hwnd, iflytek);
            let raw = raw_window_state(hwnd);
            text.push_str(&format!(
                " | {}:{}:pid{}:state={}:raw={}",
                hwnd as usize,
                window_class(hwnd),
                pid,
                state_name(state),
                raw
            ));
        }
        text
    }

    fn handle_line(line: &str) -> (String, bool) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return (String::new(), false);
        }
        let (command, argument) = match trimmed.split_once(char::is_whitespace) {
            Some((command, rest)) => (command, rest.trim()),
            None => (trimmed, ""),
        };
        match command.to_uppercase().as_str() {
            "PING" => ("OK PONG".to_owned(), false),
            "STATUS" => (query_status(), false),
            "SWITCH" => (switch_to(argument), false),
            "FOCUS" => (query_focus(), false),
            "DIAG" => (diagnostic(), false),
            "SET_HOST" => {
                if valid_host_filter(argument) {
                    {
                        let mut guard = HOST_FILTER
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        *guard = argument.to_owned();
                    }
                    (format!("OK HOST {argument}"), false)
                } else {
                    ("ERR INVALID_HOST".to_owned(), false)
                }
            }
            "QUIT" | "EXIT" => ("OK BYE".to_owned(), true),
            _ => (format!("ERR UNKNOWN_CMD {}", command.to_uppercase()), false),
        }
    }

    pub fn run() {
        let args: Vec<String> = env::args().skip(1).collect();
        let mut positional = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            if args[index] == "--host" && index + 1 < args.len() {
                let candidate = &args[index + 1];
                if valid_host_filter(candidate) {
                    let mut guard = HOST_FILTER
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    *guard = candidate.clone();
                }
                index += 2;
                continue;
            }
            positional.push(args[index].clone());
            index += 1;
        }

        if !positional.is_empty() {
            let (response, _) = handle_line(&positional.join(" "));
            let stdout = io::stdout();
            let mut output = stdout.lock();
            let _ = writeln!(output, "{response}");
            let _ = output.flush();
            return;
        }

        let stdin = io::stdin();
        let stdout = io::stdout();
        for line in stdin.lock().lines() {
            let line = match line {
                Ok(line) => line,
                Err(_) => break,
            };
            let (response, quit) = handle_line(&line);
            if !response.is_empty() {
                let mut output = stdout.lock();
                let _ = writeln!(output, "{response}");
                let _ = output.flush();
            }
            if quit {
                break;
            }
        }
    }
}
