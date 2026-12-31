//! Smart IME for OpenIDEA.
//!
//! Chinese in comments, English in code. The plugin reacts to caret/focus
//! changes, classifies the caret position with `context`, and runs the
//! separately downloaded `smart-ime-helper` to switch the real Windows input method. The helper also
//! handles Microsoft Pinyin's internal Chinese/English mode when no separate
//! English keyboard layout is installed, which OpenIDEA's built-in action does
//! not manage on such systems. No network access is involved.

mod context;

use context::Kind;
use openidea_plugin::{
    Context, Error, Event, EventKind, InputMethodChangedEvent, InputMethodSnapshot, Invocation,
    LogLevel, NotificationLevel, Plugin, Position, host, register_plugin,
};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Desired {
    English,
    Chinese,
}

impl Desired {
    fn helper_mode(self) -> &'static str {
        match self {
            Self::English => "EN",
            Self::Chinese => "ZH",
        }
    }

    fn chinese_label(self) -> &'static str {
        match self {
            Self::English => "英文",
            Self::Chinese => "中文",
        }
    }

    fn english_label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Chinese => "Chinese",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SwitchKey {
    #[default]
    Default,
    Shift,
    Control,
    CapsLock,
    CtrlSpace,
}

impl SwitchKey {
    fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "shift" => Self::Shift,
            "control" | "ctrl" => Self::Control,
            "capslock" | "caps" => Self::CapsLock,
            "ctrlspace" | "ctrl+space" | "controlspace" => Self::CtrlSpace,
            _ => Self::Default,
        }
    }

    fn helper_arg(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Shift => Some("shift"),
            Self::Control => Some("control"),
            Self::CapsLock => Some("capslock"),
            Self::CtrlSpace => Some("ctrlspace"),
        }
    }

    fn uses_shift(self) -> bool {
        matches!(self, Self::Default | Self::Shift)
    }
}

#[derive(Debug, Clone, Copy)]
struct Config {
    enabled: bool,
    string_chinese: bool,
    respect_vim: bool,
    switch_key: SwitchKey,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            string_chinese: false,
            respect_vim: true,
            switch_key: SwitchKey::Default,
        }
    }
}

impl Config {
    fn load() -> Self {
        let mut cfg = Self::default();
        if let Some(value) = host::setting_bool("enabled") {
            cfg.enabled = value;
        }
        if let Some(value) = host::setting_string("stringLanguage") {
            cfg.string_chinese = value.eq_ignore_ascii_case("chinese");
        }
        if let Some(value) = host::setting_bool("respectVimMode") {
            cfg.respect_vim = value;
        }
        if let Some(value) = host::setting_string("switchKey") {
            cfg.switch_key = SwitchKey::from_setting(&value);
        }
        cfg
    }
}

#[derive(Debug, Deserialize)]
struct VimModeEvent {
    #[serde(default)]
    mode: String,
}

fn vim_is_insert(mode: &str) -> bool {
    let mode = mode.trim().to_ascii_lowercase();
    mode.contains("insert")
        || mode.contains("replace")
        || matches!(mode.as_str(), "i" | "r" | "gi" | "gr")
}

fn desired_from_snapshot(snapshot: &InputMethodSnapshot) -> Option<Desired> {
    let language = snapshot.language.as_deref()?.trim().to_ascii_lowercase();
    if language.starts_with("zh") {
        // A Chinese keyboard layout can be in English mode (Microsoft Pinyin
        // closed or alphanumeric). The flag, not the layout language, says
        // which mode is active.
        if snapshot.ime_open == Some(false) {
            Some(Desired::English)
        } else {
            Some(Desired::Chinese)
        }
    } else if language.starts_with("en") || snapshot.ime_open == Some(false) {
        Some(Desired::English)
    } else {
        None
    }
}

fn is_chinese_ui() -> bool {
    host::locale().to_ascii_lowercase().starts_with("zh")
}

fn tr(chinese: &str, english: &str) -> String {
    if is_chinese_ui() {
        chinese.to_owned()
    } else {
        english.to_owned()
    }
}

const FOCUS_POLL_TIMER: &str = "focus-poll";
const FOCUS_POLL_MS: u32 = 300;
const SWITCH_COOLDOWN_TIMER: &str = "shift-switch-cooldown";
/// OpenIDEA recognizes a double-Shift Search Everywhere gesture when each
/// press/release step is within 300ms. After an automatic Shift switch, wait
/// longer than that before sending another one; rapid context changes in
/// between are coalesced into the final target instead of sending extra taps.
const SHIFT_COOLDOWN_MS: u32 = 400;

#[derive(Default)]
pub struct SmartIme {
    cfg: Config,
    paused: bool,
    /// Last known real input method state (from events or a fresh snapshot).
    actual: Option<Desired>,
    /// Opaque layout/source identifier for tooltips and status output.
    input_id: Option<String>,
    /// The last desired language we acted on or deliberately left alone.
    last_context: Option<Desired>,
    /// Caret classification in the focused document, if it is a supported language.
    scene: Option<Kind>,
    /// True while the built-in Vim is in a non-insert mode.
    vim_non_insert: bool,
    /// Most recent switch failure. Repeated identical failures notify once.
    last_failure: Option<String>,
    /// True when the helper declined because OpenIDEA is not the foreground app.
    last_skipped: bool,
    /// Whether the focus-polling timer is currently scheduled.
    focus_poll_armed: bool,
    /// True while the commit message field owns the keyboard focus.
    commit_focused: bool,
    /// Persistent helper child used for cheap focus checks.
    focus_child: Option<host::Child>,
    focus_child_buffer: String,
    /// True while a Shift-based automatic switch is cooling down.
    switch_cooldown_armed: bool,
    /// Final target requested by rapid caret moves during the cooldown.
    pending_switch: Option<Desired>,
    #[cfg(test)]
    test_focus_response: Option<String>,
}

impl SmartIme {
    fn effective_enabled(&self) -> bool {
        self.cfg.enabled && !self.paused
    }

    fn reload_settings(&mut self) {
        self.clear_switch_cooldown();
        self.cfg = Config::load();
        self.last_context = None;
        self.last_failure = None;
        self.last_skipped = false;
    }

    fn clear_switch_cooldown(&mut self) {
        self.pending_switch = None;
        if self.switch_cooldown_armed {
            host::cancel_schedule(SWITCH_COOLDOWN_TIMER);
            self.switch_cooldown_armed = false;
        }
    }

    /// Start the cooldown after a switch that may have tapped Shift. The
    /// cooldown is measured from helper completion, which is after the key was
    /// released, so the next automatic Shift is safely beyond OpenIDEA's
    /// double-tap step window.
    fn arm_switch_cooldown(&mut self) {
        if !self.cfg.switch_key.uses_shift() || self.last_skipped {
            return;
        }
        if self.switch_cooldown_armed {
            host::cancel_schedule(SWITCH_COOLDOWN_TIMER);
        }
        if host::schedule(SWITCH_COOLDOWN_TIMER, SHIFT_COOLDOWN_MS).is_ok() {
            self.switch_cooldown_armed = true;
        }
    }

    /// Coalescable automatic switch used for caret movement. While a Shift
    /// cooldown is active we only remember the latest target; the timer then
    /// applies it once (or skips it when the caret moved back to the current
    /// mode), preventing two synthetic Shift taps from opening Search
    /// Everywhere.
    fn request_auto_switch(&mut self, desired: Desired) {
        if self.cfg.switch_key.uses_shift() && self.switch_cooldown_armed {
            self.pending_switch = Some(desired);
            return;
        }
        self.pending_switch = None;
        self.execute_switch(desired);
        self.arm_switch_cooldown();
    }

    /// Immediate switch for explicit commands, focus changes and non-caret
    /// events; it still starts the cooldown so a following automatic caret
    /// switch cannot pair with this one.
    fn apply_switch_now(&mut self, desired: Desired) {
        self.pending_switch = None;
        self.execute_switch(desired);
        self.arm_switch_cooldown();
    }

    fn desired_for_current(&self) -> Option<Desired> {
        if self.cfg.respect_vim && self.vim_non_insert {
            return Some(Desired::English);
        }
        let scene = self.scene?;
        if scene.is_comment() || (scene == Kind::String && self.cfg.string_chinese) {
            Some(Desired::Chinese)
        } else {
            Some(Desired::English)
        }
    }

    fn refresh_input_snapshot(&mut self) {
        match host::current_input_method() {
            Ok(Some(snapshot)) => {
                let desired = desired_from_snapshot(&snapshot);
                if !snapshot.source_id.is_empty() {
                    self.input_id = Some(snapshot.source_id);
                }
                if let Some(desired) = desired {
                    self.actual = Some(desired);
                }
            }
            Ok(None) | Err(_) => {
                // No foreground reader, no window, or unsupported platform.
                // Keep whatever the input-method-changed events last told us.
            }
        }
    }

    fn execute_switch(&mut self, desired: Desired) {
        let mut args = vec!["SWITCH".to_owned(), desired.helper_mode().to_owned()];
        if let Some(key) = self.cfg.switch_key.helper_arg() {
            args.push(key.to_owned());
        }
        let outcome = host::run_process("smart-ime-helper", &args, None);
        self.last_skipped = false;
        match outcome {
            Ok(output) => {
                let line = output
                    .stdout
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default();
                if output.status == Some(0) && line.starts_with("OK ") {
                    // OK is returned only after the helper has read the new
                    // state back from the focused window, so this is an
                    // observation, not an optimistic guess.
                    self.actual = Some(desired);
                    self.last_failure = None;
                    host::log(
                        LogLevel::Debug,
                        &format!(
                            "Smart IME helper switched to {} ({line})",
                            desired.english_label()
                        ),
                    );
                } else if line.starts_with("SKIP ") {
                    // OpenIDEA was not the foreground app. Never touch another
                    // app's input method; an editor-focus event retries later.
                    self.last_skipped = true;
                    host::log(
                        LogLevel::Debug,
                        &format!("Smart IME helper skipped: {line}"),
                    );
                } else {
                    let detail = if !output.stderr.trim().is_empty() {
                        output.stderr.trim().to_owned()
                    } else if !line.is_empty() {
                        line.to_owned()
                    } else {
                        format!("helper exited with status {:?}", output.status)
                    };
                    self.report_failure(format!("smart-ime-helper: {detail}"));
                }
            }
            Err(Error::Cancelled) => {
                // The IDE cancelled the call because the plugin is reloading or
                // the project is closing; this is not a switching failure.
                host::log(
                    LogLevel::Debug,
                    "Smart IME helper call was cancelled while the plugin reloaded",
                );
            }
            Err(error) => self.report_failure(format!("smart-ime-helper: {error}")),
        }
    }

    fn report_failure(&mut self, message: String) {
        // Repeated caret movements in one broken context must not spam balloons.
        if self.last_failure.as_deref() == Some(message.as_str()) {
            return;
        }
        self.last_failure = Some(message.clone());
        host::log(
            LogLevel::Warn,
            &format!("Smart IME could not switch: {message}"),
        );
        let body = if message.contains("not trusted") {
            tr(
                &format!(
                    "无法切换输入法：{message}\n本机助手需要在一个受信任的项目窗口中运行。单独打开文件（LightEdit）或受限模式窗口不会切换输入法；请将所在文件夹作为受信任项目打开。",
                ),
                &format!(
                    "Could not switch the input method: {message}\nThe native helper can only run in a trusted project window. Single files (LightEdit) and Restricted Mode windows are not switched; open the containing folder as a trusted project."
                ),
            )
        } else {
            tr(
                &format!(
                    "无法切换输入法：{message}\n请确认已从 GitHub Release 下载并安装 smart-ime-helper.exe，并在设置 › 插件 › Smart IME 中授权，且系统已安装中文输入法。",
                ),
                &format!(
                    "Could not switch the input method: {message}\nMake sure smart-ime-helper.exe was downloaded from the GitHub Release and approved (Settings › Plugins › Smart IME), and that a Chinese input method is installed."
                ),
            )
        };
        host::notify(NotificationLevel::Warning, "Smart IME", &body);
    }

    fn ensure_focus_poll(&mut self) {
        if self.focus_poll_armed || !self.effective_enabled() {
            return;
        }
        if host::schedule(FOCUS_POLL_TIMER, FOCUS_POLL_MS).is_ok() {
            self.focus_poll_armed = true;
        }
    }

    fn stop_focus_poll(&mut self) {
        if self.focus_poll_armed {
            host::cancel_schedule(FOCUS_POLL_TIMER);
            self.focus_poll_armed = false;
        }
    }

    fn last_response_line(stdout: &str) -> Option<String> {
        stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_owned)
    }

    #[cfg(not(test))]
    fn focus_child_request(&mut self, command: &str) -> Option<String> {
        let child = self.focus_child.take()?;
        let mut response = None;
        if child.write(&format!("{command}\n")).is_ok() {
            for _ in 0..25 {
                let chunk = match child.wait(4) {
                    Ok(chunk) => chunk,
                    Err(_) => break,
                };
                if !chunk.stdout.is_empty() {
                    self.focus_child_buffer.push_str(&chunk.stdout);
                    if let Some(pos) = self.focus_child_buffer.find('\n') {
                        let line = self.focus_child_buffer[..pos].trim().to_owned();
                        self.focus_child_buffer.drain(..=pos);
                        if !line.is_empty() {
                            response = Some(line);
                            break;
                        }
                    }
                }
                if chunk.status.is_some() {
                    break;
                }
            }
        }
        if response.is_some() {
            self.focus_child = Some(child);
        }
        response
    }

    fn focus_probe_request(&mut self) -> Option<String> {
        #[cfg(test)]
        if let Some(response) = self.test_focus_response.take() {
            return Some(response);
        }
        // Production keeps one helper process alive so the UIA query does not
        // pay process startup and COM initialization on every poll.
        #[cfg(not(test))]
        for _ in 0..2 {
            if self.focus_child.is_none() {
                let command = host::Command::new("smart-ime-helper");
                match host::start(&command, None) {
                    Ok(child) => {
                        self.focus_child = Some(child);
                        self.focus_child_buffer.clear();
                    }
                    Err(_) => break,
                }
            }
            if let Some(line) = self.focus_child_request("FOCUS") {
                return Some(line);
            }
            self.focus_child = None;
            self.focus_child_buffer.clear();
        }
        // One-shot fallback (and the path used by unit tests).
        let args = ["FOCUS".to_owned()];
        let output = host::run_process("smart-ime-helper", &args, None).ok()?;
        if output.status != Some(0) {
            return None;
        }
        Self::last_response_line(&output.stdout)
    }

    fn poll_focus_and_switch(&mut self, ctx: &Invocation) -> bool {
        let Some(line) = self.focus_probe_request() else {
            return false;
        };
        match line.as_str() {
            "OK COMMIT" => {
                if !self.commit_focused || self.last_skipped {
                    self.commit_focused = true;
                    self.last_skipped = false;
                    self.last_context = Some(Desired::Chinese);
                    self.apply_switch_now(Desired::Chinese);
                    self.refresh_status();
                }
                true
            }
            "OK EDITOR" => {
                let was_commit = self.commit_focused;
                self.commit_focused = false;
                if was_commit {
                    self.last_skipped = false;
                    if ctx.editor().is_some() {
                        self.evaluate(ctx, false, false);
                    } else {
                        self.last_context = None;
                        self.pending_switch = None;
                        self.refresh_status();
                    }
                }
                true
            }
            "OK OTHER" => {
                self.commit_focused = false;
                true
            }
            other if other.starts_with("SKIP ") => {
                // OpenIDEA lost the foreground; re-entering the commit field
                // should trigger the switch again when the window returns.
                self.commit_focused = false;
                true
            }
            other if other.starts_with("OK ") => {
                self.commit_focused = false;
                true
            }
            _ => false,
        }
    }

    fn evaluate(&mut self, ctx: &Invocation, force: bool, coalesce: bool) {
        if !self.effective_enabled() {
            self.stop_focus_poll();
            self.pending_switch = None;
            self.refresh_status();
            return;
        }
        self.ensure_focus_poll();
        let Some(editor) = ctx.editor() else {
            self.scene = None;
            self.last_context = None;
            self.pending_switch = None;
            self.refresh_status();
            return;
        };
        let document = match editor.document() {
            Ok(document) => document,
            Err(error) => {
                host::log(
                    LogLevel::Debug,
                    &format!("Smart IME could not read the document: {error}"),
                );
                self.scene = None;
                self.last_context = None;
                self.pending_switch = None;
                self.refresh_status();
                return;
            }
        };
        let caret = editor
            .selections()
            .ok()
            .and_then(|selections| selections.last().copied())
            .map(|range| range.end)
            .unwrap_or(Position::default());
        self.scene = context::classify(&editor.language(), &editor.path(), &document.text, caret);
        let Some(desired) = self.desired_for_current() else {
            self.last_context = None;
            self.pending_switch = None;
            self.refresh_status();
            return;
        };
        let should_switch = force || self.last_context != Some(desired);
        // Remember the decision even when the switch fails: otherwise every
        // caret movement inside the same comment would retry a broken action.
        self.last_context = Some(desired);
        if should_switch {
            if coalesce {
                self.request_auto_switch(desired);
            } else {
                self.apply_switch_now(desired);
            }
        }
        self.refresh_status();
    }

    fn scene_label(&self) -> String {
        if self.cfg.respect_vim && self.vim_non_insert {
            return tr("Vim 普通模式", "Vim normal mode");
        }
        match self.scene {
            Some(Kind::LineComment | Kind::BlockComment) => tr("注释", "comment"),
            Some(Kind::Code) => tr("代码", "code"),
            Some(Kind::String) => tr("字符串", "string"),
            None => tr("不自动切换", "not switched"),
        }
    }

    fn auto_label(&self) -> String {
        if !self.cfg.enabled {
            tr("已在设置中关闭", "off in Settings")
        } else if self.paused {
            tr("已暂停", "paused")
        } else {
            tr("已开启", "on")
        }
    }

    fn refresh_status(&self) {
        // Two declared status bar items render the plugin icon in color and
        // grayscale; this key decides which one is visible.
        if let Err(error) = host::set_context("active", self.effective_enabled()) {
            host::log(
                LogLevel::Debug,
                &format!("Smart IME could not update the status icon state: {error}"),
            );
        }
    }

    fn summary(&self) -> String {
        let zh = is_chinese_ui();
        let target = if self.effective_enabled() {
            self.desired_for_current()
                .map(|desired| {
                    if zh {
                        desired.chinese_label()
                    } else {
                        desired.english_label()
                    }
                })
                .unwrap_or(if zh { "无需切换" } else { "none" })
        } else {
            "—"
        };
        let actual = match self.actual {
            Some(Desired::Chinese) => {
                if zh {
                    "中文"
                } else {
                    "Chinese"
                }
            }
            Some(Desired::English) => {
                if zh {
                    "英文"
                } else {
                    "English"
                }
            }
            None => {
                if zh {
                    "未知"
                } else {
                    "unknown"
                }
            }
        };
        if zh {
            let mut text = format!(
                "自动切换：{}\n当前场景：{}\n目标输入法：{}\n系统输入法：{}",
                self.auto_label(),
                self.scene_label(),
                target,
                actual
            );
            if let Some(id) = &self.input_id {
                text.push_str(&format!("\n布局标识：{id}"));
            }
            if let Some(error) = &self.last_failure {
                text.push_str(&format!("\n最近一次错误：{error}"));
            }
            text
        } else {
            let mut text = format!(
                "Auto switch: {}\nContext: {}\nTarget input method: {}\nSystem input method: {}",
                self.auto_label(),
                self.scene_label(),
                target,
                actual
            );
            if let Some(id) = &self.input_id {
                text.push_str(&format!("\nLayout id: {id}"));
            }
            if let Some(error) = &self.last_failure {
                text.push_str(&format!("\nLast error: {error}"));
            }
            text
        }
    }

    fn toggle(&mut self, ctx: &Invocation) -> Result<(), Error> {
        if !self.cfg.enabled {
            self.stop_focus_poll();
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr(
                    "自动切换已在设置中关闭。请打开 Smart IME 设置启用它。",
                    "Automatic switching is turned off in Settings. Enable it in the Smart IME settings first.",
                ),
            );
            return Ok(());
        }
        self.paused = !self.paused;
        host::storage::set("paused", if self.paused { "true" } else { "false" })?;
        self.last_context = None;
        self.last_failure = None;
        self.last_skipped = false;
        if self.paused {
            self.commit_focused = false;
            self.stop_focus_poll();
            self.clear_switch_cooldown();
            self.refresh_status();
        } else {
            self.evaluate(ctx, true, false);
        }
        host::notify(
            NotificationLevel::Info,
            "Smart IME",
            &if self.paused {
                tr(
                    "已暂停自动切换。再次点击状态栏或运行命令可恢复。",
                    "Automatic switching paused. Click the status bar again or run the command to resume.",
                )
            } else {
                tr("已开启自动切换。", "Automatic switching resumed.")
            },
        );
        Ok(())
    }

    fn apply_now(&mut self, ctx: &Invocation) {
        if !self.effective_enabled() {
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr(
                    "自动切换当前未开启（已暂停或在设置中关闭）。",
                    "Automatic switching is currently off (paused or disabled in Settings).",
                ),
            );
            return;
        }
        self.refresh_input_snapshot();
        self.last_context = None;
        self.last_failure = None;
        self.last_skipped = false;
        self.evaluate(ctx, true, false);
        if self.last_failure.is_some() {
            // execute_switch already showed a warning for this failure.
        } else if self.last_skipped {
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr(
                    "OpenIDEA 不在前台，未切换输入法。请切回 OpenIDEA 后再试。",
                    "OpenIDEA is not in the foreground, so the input method was not changed. Switch back to OpenIDEA and try again.",
                ),
            );
        } else if let Some(desired) = self.last_context {
            let language = if is_chinese_ui() {
                desired.chinese_label()
            } else {
                desired.english_label()
            };
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr(
                    &format!("已按当前位置切换为{language}。"),
                    &format!("Switched to {language} for the current position."),
                ),
            );
        } else if ctx.editor().is_none() {
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr("没有活动的文本编辑器。", "There is no active text editor."),
            );
        } else {
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr(
                    "当前位置所在的文件类型不参与自动切换。",
                    "The file type at the caret is not handled by automatic switching.",
                ),
            );
        }
    }

    fn manual_switch(&mut self, desired: Desired) {
        self.last_failure = None;
        self.last_skipped = false;
        self.apply_switch_now(desired);
        if self.last_failure.is_some() {
            return;
        }
        if self.last_skipped {
            host::notify(
                NotificationLevel::Info,
                "Smart IME",
                &tr(
                    "OpenIDEA 不在前台，未切换输入法。请切回 OpenIDEA 后再试。",
                    "OpenIDEA is not in the foreground, so the input method was not changed. Switch back to OpenIDEA and try again.",
                ),
            );
            return;
        }
        // Keep a manual choice in effect for the current editing context.
        // Remember what automatic switching would have chosen, but leave
        // `actual` as the state just applied so the next caret move in the
        // same context does not immediately undo the user's choice.
        if let Some(auto) = self.desired_for_current() {
            self.last_context = Some(auto);
        }
        let language = if is_chinese_ui() {
            desired.chinese_label()
        } else {
            desired.english_label()
        };
        host::notify(
            NotificationLevel::Info,
            "Smart IME",
            &tr(
                &format!("已切换到{language}。"),
                &format!("Switched to {language}."),
            ),
        );
        self.refresh_status();
    }
}

impl Plugin for SmartIme {
    fn activate(&mut self, ctx: &Context) -> Result<(), Error> {
        self.reload_settings();
        self.paused = matches!(host::storage::get("paused"), Ok(Some(value)) if value == "true");
        self.vim_non_insert = false;
        self.focus_poll_armed = false;
        self.commit_focused = false;
        self.focus_child = None;
        self.focus_child_buffer.clear();
        host::subscribe(EventKind::CaretMoved)?;
        host::subscribe(EventKind::EditorFocused)?;
        host::subscribe(EventKind::InputModeChanged)?;
        host::subscribe(EventKind::InputMethodChanged)?;
        host::subscribe(EventKind::SettingsChanged)?;
        self.refresh_status();
        host::log(
            LogLevel::Info,
            &format!(
                "Smart IME {} activated on plugin API {}",
                ctx.plugin_version, ctx.api_version
            ),
        );
        Ok(())
    }

    fn deactivate(&mut self) {
        self.stop_focus_poll();
        self.clear_switch_cooldown();
        if let Some(child) = self.focus_child.take() {
            let _ = child.kill();
        }
        self.commit_focused = false;
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let result = match id {
            "toggle" => {
                self.toggle(ctx)?;
                Ok(None)
            }
            "apply-now" => {
                self.apply_now(ctx);
                Ok(None)
            }
            "switch-en" => {
                self.manual_switch(Desired::English);
                Ok(None)
            }
            "switch-zh" => {
                self.manual_switch(Desired::Chinese);
                Ok(None)
            }
            "status" => Ok(Some(self.summary())),
            "open-settings" => {
                host::open_settings(None)?;
                Ok(None)
            }
            other => Err(Error::NotFound(format!("command {other}"))),
        };
        if self.effective_enabled() {
            self.ensure_focus_poll();
        } else {
            self.stop_focus_poll();
        }
        result
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        let cooldown_tick = events
            .iter()
            .any(|event| matches!(event, Event::Timer(id) if id == SWITCH_COOLDOWN_TIMER));
        if cooldown_tick {
            // The cooldown has elapsed. Clear the flag before evaluating this
            // batch so a caret/focus event arriving with the timer can switch
            // immediately and arm a fresh cooldown; the old pending target is
            // then either replaced by that evaluation or flushed below.
            self.switch_cooldown_armed = false;
        }
        let mut need_evaluate = false;
        let mut force = false;
        let mut coalesce = false;
        let mut poll_tick = false;
        for event in events {
            match event {
                Event::Timer(id) if id == FOCUS_POLL_TIMER => {
                    self.focus_poll_armed = false;
                    poll_tick = true;
                }
                Event::EditorFocused(_) => {
                    // A fresh editor must be evaluated even if the previous
                    // editor had the same desired language.
                    self.refresh_input_snapshot();
                    self.last_context = None;
                    need_evaluate = true;
                    force = true;
                    coalesce = false;
                }
                Event::Other { kind, data } => match kind.as_str() {
                    "caret-moved" => {
                        need_evaluate = true;
                        coalesce = true;
                    }
                    "settings-changed" => {
                        self.reload_settings();
                        need_evaluate = true;
                        force = true;
                        coalesce = false;
                    }
                    "input-method-changed" => {
                        if let Ok(change) = serde_json::from_str::<InputMethodChangedEvent>(data) {
                            // Do not re-evaluate here: a manual switch inside a
                            // comment must be respected until the context or
                            // focus actually changes.
                            self.actual = Some(if change.language.eq_ignore_ascii_case("CN") {
                                Desired::Chinese
                            } else {
                                Desired::English
                            });
                            if !change.hkl.is_empty() {
                                self.input_id = Some(change.hkl);
                            }
                        }
                    }
                    "input-mode-changed" => {
                        if let Ok(change) = serde_json::from_str::<VimModeEvent>(data)
                            && !change.mode.trim().is_empty()
                        {
                            self.vim_non_insert = !vim_is_insert(&change.mode);
                            need_evaluate = true;
                            coalesce = false;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if need_evaluate {
            self.evaluate(ctx, force, coalesce);
        } else if !poll_tick {
            self.refresh_status();
        }
        if poll_tick {
            if self.effective_enabled() {
                if self.poll_focus_and_switch(ctx) {
                    self.ensure_focus_poll();
                }
            } else {
                self.stop_focus_poll();
                self.refresh_status();
            }
        } else if self.effective_enabled() {
            self.ensure_focus_poll();
        } else {
            self.stop_focus_poll();
        }
        if cooldown_tick {
            if self.effective_enabled() {
                if self.pending_switch.take().is_some() {
                    let current = if self.commit_focused {
                        Some(Desired::Chinese)
                    } else {
                        self.desired_for_current()
                    };
                    match current {
                        Some(current) => {
                            self.last_context = Some(current);
                            if self.actual != Some(current) {
                                self.apply_switch_now(current);
                            }
                        }
                        None => self.last_context = None,
                    }
                }
            } else {
                self.pending_switch = None;
            }
            self.refresh_status();
        }
    }
}

register_plugin!(SmartIme);

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::{ContextValue, ProcessOutput, mock::MockHost};
    use std::cell::RefCell;
    use std::rc::Rc;

    const CAPS: &[&str] = &[
        "events",
        "events.input",
        "editor.read",
        "storage",
        "process:smart-ime-helper",
    ];

    fn setup() -> (MockHost, Rc<RefCell<Vec<String>>>) {
        let host = MockHost::install().with_capabilities(CAPS);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&calls);
        host.on_process("smart-ime-helper", move |args, _stdin| {
            log.borrow_mut().push(args.join(" "));
            Ok(ProcessOutput {
                status: Some(0),
                stdout: format!("OK {}\n", args.get(1).map(String::as_str).unwrap_or("")),
                stderr: String::new(),
            })
        });
        (host, calls)
    }

    fn activate(plugin: &mut SmartIme, host: &MockHost) {
        plugin.activate(&host.context("smartime.openidea")).unwrap();
    }

    fn fire_switch_cooldown(host: &MockHost, plugin: &mut SmartIme) {
        let timer = host
            .fire_timer(SWITCH_COOLDOWN_TIMER)
            .expect("switch cooldown timer");
        plugin.handle_events(&[timer], &host.invocation());
    }

    fn icon_active(host: &MockHost) -> bool {
        matches!(
            host.context_keys().get("active"),
            Some(ContextValue::Flag(true))
        )
    }

    fn caret_event() -> Event {
        Event::Other {
            kind: "caret-moved".into(),
            data: r#"{"path":"a.cs","line":0,"col":0,"settled":true}"#.into(),
        }
    }

    fn input_method_event(language: &str) -> Event {
        Event::Other {
            kind: "input-method-changed".into(),
            data: format!(
                r#"{{"language":"{language}","hkl":"08040804","imeOpen":{}}}"#,
                language == "CN"
            ),
        }
    }

    fn vim_event(mode: &str) -> Event {
        Event::Other {
            kind: "input-mode-changed".into(),
            data: format!(r#"{{"path":"a.cs","mode":"{mode}","sub":null}}"#),
        }
    }

    #[test]
    fn activation_subscribes_to_the_events_it_needs() {
        let (host, _calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        let subscriptions = host.subscriptions();
        for kind in [
            EventKind::CaretMoved,
            EventKind::EditorFocused,
            EventKind::InputModeChanged,
            EventKind::InputMethodChanged,
            EventKind::SettingsChanged,
        ] {
            assert!(subscriptions.contains(&kind), "{kind:?}");
        }
        assert!(icon_active(&host), "the colored status icon is visible");
        assert!(
            host.logs()
                .iter()
                .any(|(_, message)| message.contains("activated"))
        );
    }

    #[test]
    fn comment_switches_to_chinese_and_code_to_english() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);

        host.open_editor(
            "/project/A.cs",
            "csharp",
            "class A {\n    // 注释\n    int x = 1;\n}\n",
            &[(1, 8, 1, 8)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH"]);
        assert_eq!(plugin.actual, Some(Desired::Chinese));
        assert!(icon_active(&host));
        // Let the Shift cooldown expire as it would after a normal pause.
        fire_switch_cooldown(&host, &mut plugin);

        host.open_editor(
            "/project/A.cs",
            "csharp",
            "class A {\n    // 注释\n    int x = 1;\n}\n",
            &[(2, 8, 2, 8)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH", "SWITCH EN"]);
        assert_eq!(plugin.actual, Some(Desired::English));
        assert!(icon_active(&host));
    }

    #[test]
    fn moving_within_the_same_context_does_not_call_the_action_again() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor(
            "/project/A.cs",
            "csharp",
            "// 一二三四五六\n// 七八九十\n",
            &[(0, 4, 0, 4)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        host.open_editor(
            "/project/A.cs",
            "csharp",
            "// 一二三四五六\n// 七八九十\n",
            &[(0, 7, 0, 7)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        host.open_editor(
            "/project/A.cs",
            "csharp",
            "// 一二三四五六\n// 七八九十\n",
            &[(1, 5, 1, 5)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH"]);
    }

    #[test]
    fn manual_input_switch_inside_the_same_context_is_respected_until_context_changes() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(calls.borrow().len(), 1);

        plugin.handle_events(&[input_method_event("EN")], &host.invocation());
        assert_eq!(plugin.actual, Some(Desired::English));
        // Same comment context: do not fight the user's manual switch.
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(calls.borrow().len(), 1);
        fire_switch_cooldown(&host, &mut plugin);

        // Leaving the comment and coming back triggers the automatic switch again.
        host.open_editor(
            "/project/A.cs",
            "csharp",
            "// 注释\nint x = 1;",
            &[(1, 3, 1, 3)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        fire_switch_cooldown(&host, &mut plugin);
        host.open_editor(
            "/project/A.cs",
            "csharp",
            "// 注释\nint x = 1;",
            &[(0, 3, 0, 3)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH", "SWITCH EN", "SWITCH ZH"]);
    }

    #[test]
    fn string_language_setting_changes_only_string_contexts() {
        let (host, calls) = setup();
        host.set_setting("stringLanguage", "\"chinese\"");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor(
            "/project/a.py",
            "python",
            "x = \"hello\"\n# 注释\n",
            &[(0, 8, 0, 8)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH"]);
        host.open_editor(
            "/project/a.py",
            "python",
            "x = \"hello\"\n# 注释\n",
            &[(1, 2, 1, 2)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        // Comment is also Chinese, so the desired language did not change.
        assert_eq!(calls.borrow().len(), 1);
        fire_switch_cooldown(&host, &mut plugin);
        host.open_editor(
            "/project/a.py",
            "python",
            "x = \"hello\"\n# 注释\n",
            &[(0, 0, 0, 0)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH", "SWITCH EN"]);
    }

    #[test]
    fn default_strings_are_english() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor(
            "/project/a.ts",
            "typescript",
            "const s = \"// not a comment\";\n",
            &[(0, 14, 0, 14)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH EN"]);
        assert_eq!(plugin.scene, Some(Kind::String));
    }

    #[test]
    fn editor_focus_refreshes_the_os_snapshot_and_forces_an_evaluation() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.set_input_method(Some(openidea_plugin::InputMethodSnapshot {
            source_id: "00000804".into(),
            language: Some("zh-CN".into()),
            ime_open: Some(true),
        }));
        host.open_editor("/project/A.cs", "csharp", "int x = 1;", &[(0, 3, 0, 3)]);
        plugin.handle_events(
            &[Event::EditorFocused(Some("/project/A.cs".into()))],
            &host.invocation(),
        );
        assert_eq!(*calls.borrow(), ["SWITCH EN"]);
        assert_eq!(plugin.actual, Some(Desired::English));
        assert!(icon_active(&host));
        assert_eq!(plugin.input_id.as_deref(), Some("00000804"));
    }

    #[test]
    fn a_chinese_layout_with_a_closed_ime_snapshot_is_english_mode() {
        let snapshot = |ime_open| InputMethodSnapshot {
            source_id: "08040804".into(),
            language: Some("zh-CN".into()),
            ime_open,
        };
        // Microsoft Pinyin only: the layout stays Chinese while its internal
        // mode alternates between Chinese and English.
        assert_eq!(
            desired_from_snapshot(&snapshot(Some(true))),
            Some(Desired::Chinese)
        );
        assert_eq!(
            desired_from_snapshot(&snapshot(Some(false))),
            Some(Desired::English)
        );
        let english_layout = InputMethodSnapshot {
            source_id: "04090409".into(),
            language: Some("en-US".into()),
            ime_open: Some(false),
        };
        assert_eq!(
            desired_from_snapshot(&english_layout),
            Some(Desired::English)
        );
    }

    #[test]
    fn vim_normal_mode_forces_english_and_insert_mode_returns_to_the_context() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        plugin.handle_events(&[vim_event("normal")], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH", "SWITCH EN"]);
        plugin.handle_events(&[vim_event("insert")], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH", "SWITCH EN", "SWITCH ZH"]);
        plugin.handle_events(&[vim_event("visual")], &host.invocation());
        assert_eq!(calls.borrow().len(), 4);
    }

    #[test]
    fn disabling_the_setting_stops_switching_and_re_enabling_applies_it() {
        let (host, calls) = setup();
        host.set_setting("enabled", "false");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert!(calls.borrow().is_empty());
        assert!(!icon_active(&host), "the grayscale icon is visible");

        host.set_setting("enabled", "true");
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: r#"["enabled"]"#.into(),
            }],
            &host.invocation(),
        );
        assert_eq!(*calls.borrow(), ["SWITCH ZH"]);
    }

    #[test]
    fn pause_is_persisted_and_blocks_switching_until_resumed() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "int x = 1;", &[(0, 3, 0, 3)]);
        plugin
            .run_command("toggle", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.storage().get("paused").map(String::as_str),
            Some("true")
        );
        assert!(!icon_active(&host));
        assert!(calls.borrow().is_empty());

        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert!(calls.borrow().is_empty());

        // A fresh instance restores the paused state from storage.
        let mut restored = SmartIme::default();
        activate(&mut restored, &host);
        assert!(restored.paused);
        restored
            .run_command("toggle", &host.invocation(), None)
            .unwrap();
        assert_eq!(
            host.storage().get("paused").map(String::as_str),
            Some("false")
        );
        assert_eq!(*calls.borrow(), ["SWITCH ZH"]);
    }

    #[test]
    fn a_failed_helper_notifies_once_and_can_be_retried_with_apply_now() {
        let (host, calls) = setup();
        host.on_process("smart-ime-helper", |_args, _stdin| {
            Ok(ProcessOutput {
                status: Some(0),
                stdout: "ERR MODE_SWITCH_FAILED IME mode stayed EN\n".into(),
                stderr: String::new(),
            })
        });
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(host.notifications().len(), 1);
        assert!(plugin.last_failure.is_some());
        assert!(icon_active(&host));
        assert_eq!(calls.borrow().len(), 0);

        // The status command reports the error instead of hiding it.
        let summary = plugin
            .run_command("status", &host.invocation(), None)
            .unwrap()
            .unwrap();
        assert!(summary.contains("MODE_SWITCH_FAILED"));

        // A later explicit retry goes through the helper again.
        plugin
            .run_command("apply-now", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.notifications().len(), 2);
    }

    #[test]
    fn background_skip_is_not_a_failure_and_apply_now_explains_it() {
        let (host, _calls) = setup();
        host.on_process("smart-ime-helper", |_args, _stdin| {
            Ok(ProcessOutput {
                status: Some(0),
                stdout: "SKIP NOT_HOST chrome.exe\n".into(),
                stderr: String::new(),
            })
        });
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert!(plugin.last_skipped);
        assert!(plugin.last_failure.is_none());
        assert!(host.notifications().is_empty());
        assert!(icon_active(&host));

        plugin
            .run_command("apply-now", &host.invocation(), None)
            .unwrap();
        assert_eq!(host.notifications().len(), 1);
        assert!(
            host.notifications()[0]
                .body
                .contains("not in the foreground")
        );
    }

    #[test]
    fn unsupported_files_never_switch_and_do_not_leave_stale_targets() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor(
            "/project/README.md",
            "markdown",
            "<!-- 注释 -->",
            &[(0, 6, 0, 6)],
        );
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert!(calls.borrow().is_empty());
        assert_eq!(plugin.scene, None);
        assert!(
            plugin.summary().contains("不自动切换") || plugin.summary().contains("not switched")
        );
    }

    #[test]
    fn status_bar_click_toggles_and_reports_the_pause_state() {
        let (host, _calls) = setup();
        host.set_locale("zh-CN");
        host.set_setting("enabled", "true");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "int x = 1;", &[(0, 3, 0, 3)]);
        plugin
            .run_command("toggle", &host.invocation(), None)
            .unwrap();
        assert!(!icon_active(&host), "the grayscale icon is visible");
        assert!(host.notifications().last().unwrap().body.contains("已暂停"));
        plugin
            .run_command("toggle", &host.invocation(), None)
            .unwrap();
        assert!(icon_active(&host), "the colored plugin icon is visible");
    }

    #[test]
    fn commit_message_focus_switches_to_chinese_and_editor_focus_restores_code() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "int x = 1;", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH EN"]);
        assert_eq!(host.timers().get("focus-poll"), Some(&300));

        // The user clicks the commit message box. OpenIDEA emits no editor or
        // caret event there, so the focus poll detects it through UI Automation.
        plugin.test_focus_response = Some("OK COMMIT".to_owned());
        let timer = host.fire_timer("focus-poll").unwrap();
        plugin.handle_events(&[timer], &host.invocation());
        assert!(plugin.commit_focused);
        assert_eq!(*calls.borrow(), ["SWITCH EN", "SWITCH ZH"]);
        assert!(host.timers().contains_key("focus-poll"));

        // Staying in the commit field does not re-switch or fight a manual
        // English switch inside the message.
        plugin.test_focus_response = Some("OK COMMIT".to_owned());
        let timer = host.fire_timer("focus-poll").unwrap();
        plugin.handle_events(&[timer], &host.invocation());
        assert_eq!(calls.borrow().len(), 2);

        // Returning to the code editor restores the code context (English).
        plugin.test_focus_response = Some("OK EDITOR".to_owned());
        let timer = host.fire_timer("focus-poll").unwrap();
        plugin.handle_events(&[timer], &host.invocation());
        assert!(!plugin.commit_focused);
        assert_eq!(*calls.borrow(), ["SWITCH EN", "SWITCH ZH", "SWITCH EN"]);
        assert!(host.timers().contains_key("focus-poll"));

        // Pausing stops the focus polling timer.
        plugin
            .run_command("toggle", &host.invocation(), None)
            .unwrap();
        assert!(!host.timers().contains_key("focus-poll"));
    }

    #[test]
    fn manual_switch_commands_apply_immediately_and_keep_the_context() {
        let (host, calls) = setup();
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "int x = 1;", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH EN"]);

        // Manual switches work regardless of the automatic rule.
        plugin
            .run_command("switch-zh", &host.invocation(), None)
            .unwrap();
        assert_eq!(*calls.borrow(), ["SWITCH EN", "SWITCH ZH"]);
        assert_eq!(plugin.actual, Some(Desired::Chinese));

        // A caret move in the same context does not undo the manual choice.
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH EN", "SWITCH ZH"]);

        // The buttons also work while automatic switching is paused.
        plugin
            .run_command("toggle", &host.invocation(), None)
            .unwrap();
        assert!(plugin.paused);
        plugin
            .run_command("switch-en", &host.invocation(), None)
            .unwrap();
        assert_eq!(*calls.borrow(), ["SWITCH EN", "SWITCH ZH", "SWITCH EN"]);
        assert_eq!(plugin.actual, Some(Desired::English));
        let messages = host.notifications();
        assert!(
            messages
                .iter()
                .any(|message| message.body.contains("Switched to English"))
        );
    }

    #[test]
    fn switch_key_setting_is_forwarded_to_the_helper() {
        let (host, calls) = setup();
        host.set_setting("switchKey", "\"control\"");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        host.open_editor("/project/A.cs", "csharp", "int x = 1;", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH EN control"]);

        host.open_editor("/project/A.cs", "csharp", "// 注释", &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH EN control", "SWITCH ZH control"]);
    }

    #[test]
    fn shift_cooldown_coalesces_rapid_round_trip_caret_moves() {
        let (host, calls) = setup();
        host.set_setting("switchKey", "\"shift\"");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        let text = "// 注释\nint x = 1;\n";
        host.open_editor("/project/A.cs", "csharp", text, &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);
        assert!(plugin.switch_cooldown_armed);
        assert_eq!(
            host.timers().get(SWITCH_COOLDOWN_TIMER),
            Some(&SHIFT_COOLDOWN_MS)
        );

        // Moving to code and back within the cooldown sends no extra Shift.
        host.open_editor("/project/A.cs", "csharp", text, &[(1, 3, 1, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);
        assert_eq!(plugin.pending_switch, Some(Desired::English));
        assert_eq!(plugin.actual, Some(Desired::Chinese));

        host.open_editor("/project/A.cs", "csharp", text, &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);
        assert_eq!(plugin.pending_switch, Some(Desired::Chinese));

        // The final position is the comment again: it already matches the
        // actual mode, so the timer expires without calling the helper.
        fire_switch_cooldown(&host, &mut plugin);
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);
        assert_eq!(plugin.actual, Some(Desired::Chinese));
        assert_eq!(plugin.pending_switch, None);
        assert!(!plugin.switch_cooldown_armed);
        assert!(!host.timers().contains_key(SWITCH_COOLDOWN_TIMER));
    }

    #[test]
    fn shift_cooldown_applies_only_the_final_target_once() {
        let (host, calls) = setup();
        host.set_setting("switchKey", "\"shift\"");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        let text = "// 注释\nint x = 1;\n";
        host.open_editor("/project/A.cs", "csharp", text, &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);

        // Move code -> comment -> code during the cooldown. Only the last
        // target (English) is applied when the cooldown expires.
        for caret in [(1, 3), (0, 3), (1, 3)] {
            host.open_editor(
                "/project/A.cs",
                "csharp",
                text,
                &[(caret.0, caret.1, caret.0, caret.1)],
            );
            plugin.handle_events(&[caret_event()], &host.invocation());
        }
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);
        assert_eq!(plugin.pending_switch, Some(Desired::English));

        fire_switch_cooldown(&host, &mut plugin);
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift", "SWITCH EN shift"]);
        assert_eq!(plugin.actual, Some(Desired::English));
        assert_eq!(plugin.pending_switch, None);
        assert!(plugin.switch_cooldown_armed);
        assert_eq!(
            host.timers().get(SWITCH_COOLDOWN_TIMER),
            Some(&SHIFT_COOLDOWN_MS)
        );

        // Nothing else was requested during the new cooldown.
        fire_switch_cooldown(&host, &mut plugin);
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift", "SWITCH EN shift"]);
        assert!(!plugin.switch_cooldown_armed);
    }

    #[test]
    fn non_shift_switch_modes_do_not_arm_shift_cooldown() {
        let (host, calls) = setup();
        host.set_setting("switchKey", "\"control\"");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        let text = "// 注释\nint x = 1;\n";
        host.open_editor("/project/A.cs", "csharp", text, &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH control"]);
        assert!(!plugin.switch_cooldown_armed);
        assert!(!host.timers().contains_key(SWITCH_COOLDOWN_TIMER));

        host.open_editor("/project/A.cs", "csharp", text, &[(1, 3, 1, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH control", "SWITCH EN control"]);
        assert!(!host.timers().contains_key(SWITCH_COOLDOWN_TIMER));
    }

    #[test]
    fn cooldown_timer_arriving_with_a_caret_event_switches_once_and_rearms() {
        let (host, calls) = setup();
        host.set_setting("switchKey", "\"shift\"");
        let mut plugin = SmartIme::default();
        activate(&mut plugin, &host);
        let text = "// 注释\nint x = 1;\n";
        host.open_editor("/project/A.cs", "csharp", text, &[(0, 3, 0, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift"]);

        // The caret moved to code while the cooldown was running. Deliver the
        // cooldown timer and that caret event in the same batch: the latest
        // target is applied once and a fresh cooldown is armed.
        host.open_editor("/project/A.cs", "csharp", text, &[(1, 3, 1, 3)]);
        plugin.handle_events(&[caret_event()], &host.invocation());
        assert_eq!(plugin.pending_switch, Some(Desired::English));
        let timer = host.fire_timer(SWITCH_COOLDOWN_TIMER).unwrap();
        plugin.handle_events(&[timer, caret_event()], &host.invocation());
        assert_eq!(*calls.borrow(), ["SWITCH ZH shift", "SWITCH EN shift"]);
        assert_eq!(plugin.pending_switch, None);
        assert!(plugin.switch_cooldown_armed);
        assert_eq!(
            host.timers().get(SWITCH_COOLDOWN_TIMER),
            Some(&SHIFT_COOLDOWN_MS)
        );
    }
}
