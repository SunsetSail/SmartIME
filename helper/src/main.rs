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
//!
//! Commands (one per line or as positional arguments):
//!   PING | STATUS | DIAG | SWITCH EN|ZH|TOGGLE | SET_HOST <name> | QUIT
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
    const VK_MENU: i32 = 0x12;
    const VK_LWIN: i32 = 0x5B;
    const VK_SPACE: u8 = 0x20;
    const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    static HOST_FILTER: LazyLock<Mutex<String>> =
        LazyLock::new(|| Mutex::new("openidea".to_owned()));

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
    fn read_window_ime_state(hwnd: Hwnd) -> i32 {
        with_thread_attached(hwnd, || unsafe {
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

    fn read_ime_state(windows: &[Hwnd]) -> (i32, Option<Hwnd>) {
        for hwnd in windows {
            let state = read_window_ime_state(*hwnd);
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

    fn try_set_chinese_mode(
        chinese: bool,
        fg: Hwnd,
        fg_thread: u32,
        windows: &[Hwnd],
        detail: &mut String,
    ) -> bool {
        let desired = i32::from(chinese);
        let (current, _) = read_ime_state(windows);
        if current == desired {
            return true;
        }

        for hwnd in windows {
            apply_ime_state(*hwnd, chinese);
        }
        thread::sleep(Duration::from_millis(35));
        if read_ime_state(windows).0 == desired {
            return true;
        }

        // Some IMEs only honor their own Shift shortcut for switching between
        // Chinese and English within the same Chinese keyboard layout.
        if primary_language(current_layout(fg_thread)) != LANG_CHINESE {
            *detail = "layout is not Chinese".to_owned();
            return false;
        }
        if physical_modifier_down() {
            *detail = "a modifier key is held".to_owned();
            return false;
        }
        // Re-check the foreground window immediately before injecting input.
        match ensure_host_foreground() {
            Ok((fg2, _)) if fg2 == fg => {}
            _ => {
                *detail = "foreground changed".to_owned();
                return false;
            }
        }
        tap_key(VK_SHIFT as u8, 0x2A, false);
        thread::sleep(Duration::from_millis(70));
        let (current, _) = read_ime_state(windows);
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
        if primary_language(current_layout(fg_thread)) == target_language {
            return true;
        }

        for hwnd in windows {
            unsafe {
                post_message_w(*hwnd, WM_INPUTLANGCHANGEREQUEST, 0, target_hkl as isize);
            }
        }
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(10));
            if primary_language(current_layout(fg_thread)) == target_language {
                return true;
            }
        }

        // Some windows ignore WM_INPUTLANGCHANGEREQUEST. Win+Space is the
        // system input-language hotkey and cycles through installed layouts.
        let max_attempts = std::cmp::max(2, installed_layouts().len() + 1);
        for _ in 0..max_attempts {
            if primary_language(current_layout(fg_thread)) == target_language {
                return true;
            }
            if physical_modifier_down() {
                return false;
            }
            match ensure_host_foreground() {
                Ok((fg2, _)) if fg2 == fg => {}
                _ => return false,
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
        primary_language(current_layout(fg_thread)) == target_language
    }

    fn current_mode_name(fg: Hwnd, fg_thread: u32) -> String {
        let windows = target_windows(fg, fg_thread);
        let (state, _) = read_ime_state(&windows);
        if state >= 0 {
            return state_name(state).to_owned();
        }
        let primary = primary_language(current_layout(fg_thread));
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
            Ok((fg, fg_thread)) => format!("OK {}", current_mode_name(fg, fg_thread)),
        }
    }

    fn switch_to(target: &str) -> String {
        let mode = target.trim().to_uppercase();
        let mut canonical = match mode.as_str() {
            "EN" | "ENGLISH" | "EN-US" => "EN",
            "ZH" | "CN" | "CHINESE" | "ZH-CN" => "ZH",
            "TOGGLE" | "SWITCH" => "TOGGLE",
            _ => return format!("ERR UNKNOWN_TARGET {target}"),
        };

        let (fg, fg_thread) = match ensure_host_foreground() {
            Ok(value) => value,
            Err(skip) => return skip,
        };

        let mut windows = target_windows(fg, fg_thread);
        if canonical == "TOGGLE" {
            let (current, _) = read_ime_state(&windows);
            canonical = if current == 1 {
                "EN"
            } else if current == 0 {
                "ZH"
            } else if primary_language(current_layout(fg_thread)) == LANG_CHINESE {
                "EN"
            } else {
                "ZH"
            };
        }

        let layouts = installed_layouts();
        let want_chinese = canonical == "ZH";

        if want_chinese {
            if primary_language(current_layout(fg_thread)) != LANG_CHINESE {
                let chinese_layout = find_layout(&layouts, LANG_CHINESE);
                if chinese_layout.is_null() {
                    return "ERR NO_CHINESE_LAYOUT".to_owned();
                }
                windows = target_windows(fg, fg_thread);
                if !try_switch_layout(fg, fg_thread, &windows, chinese_layout, LANG_CHINESE) {
                    return format!(
                        "ERR LAYOUT_SWITCH_FAILED {}",
                        format_hkl(current_layout(fg_thread))
                    );
                }
            }
            thread::sleep(Duration::from_millis(20));
            windows = target_windows(fg, fg_thread);
            let mut detail = String::new();
            if try_set_chinese_mode(true, fg, fg_thread, &windows, &mut detail) {
                return "OK ZH".to_owned();
            }
            return format!("ERR MODE_SWITCH_FAILED {detail}");
        }

        // English target. A separate English keyboard layout is the cleanest
        // switch when the user has installed one.
        let english_layout = find_layout(&layouts, LANG_ENGLISH);
        let before = primary_language(current_layout(fg_thread));
        if !english_layout.is_null() && before != LANG_ENGLISH {
            windows = target_windows(fg, fg_thread);
            if try_switch_layout(fg, fg_thread, &windows, english_layout, LANG_ENGLISH) {
                return "OK EN".to_owned();
            }
        }
        if primary_language(current_layout(fg_thread)) == LANG_ENGLISH {
            return "OK EN".to_owned();
        }

        // Common single-layout setup (for example Microsoft Pinyin only):
        // turn the Chinese IME's own Chinese mode off.
        if primary_language(current_layout(fg_thread)) == LANG_CHINESE {
            windows = target_windows(fg, fg_thread);
            let mut detail = String::new();
            if try_set_chinese_mode(false, fg, fg_thread, &windows, &mut detail) {
                return "OK EN".to_owned();
            }
            // Last resort: if an English layout exists, try it again after the
            // mode switch failed.
            if !english_layout.is_null() {
                windows = target_windows(fg, fg_thread);
                if try_switch_layout(fg, fg_thread, &windows, english_layout, LANG_ENGLISH) {
                    return "OK EN".to_owned();
                }
            }
            return format!("ERR MODE_SWITCH_FAILED {detail}");
        }

        // Current layout is neither Chinese nor English. Try the Chinese layout
        // and use its alphanumeric mode.
        let chinese_layout = find_layout(&layouts, LANG_CHINESE);
        if !chinese_layout.is_null() {
            windows = target_windows(fg, fg_thread);
            if try_switch_layout(fg, fg_thread, &windows, chinese_layout, LANG_CHINESE) {
                windows = target_windows(fg, fg_thread);
                let mut detail = String::new();
                if try_set_chinese_mode(false, fg, fg_thread, &windows, &mut detail) {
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
        let (fg, fg_thread) = match ensure_host_foreground() {
            Ok(value) => value,
            Err(skip) => return skip,
        };
        let mut text = format!(
            "OK DIAG hkl={} layouts=",
            format_hkl(current_layout(fg_thread))
        );
        for (index, hkl) in installed_layouts().iter().enumerate() {
            if index > 0 {
                text.push(',');
            }
            text.push_str(&format_hkl(*hkl));
        }
        for hwnd in target_windows(fg, fg_thread) {
            let mut pid = 0u32;
            unsafe {
                get_window_thread_process_id(hwnd, &mut pid);
            }
            let state = read_window_ime_state(hwnd);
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
