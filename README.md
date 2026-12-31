# Smart IME for OpenIDEA

**在注释里自动切到中文输入法，在代码里自动切回英文输入法**。

这是一个 OpenIDEA 原生 WASM 插件（Rust + `openidea-plugin` SDK，插件 API 1.26）。插件搭配一个轻量本机助手 `smart-ime-helper.exe`，用于真正切换 Windows 输入法状态；**即使系统只安装了微软拼音等中文输入法、没有单独的英文键盘布局，也能在中文/英文模式之间切换**。插件包 `.oiplugin` 与本机助手分别发布在 [GitHub Releases](https://github.com/SunsetSail/SmartIME/releases/latest)。

已验证的环境：Windows 11、OpenIDEA 0.1.63（插件 API 1.26）与 0.1.64（插件 API 1.27）。在仅安装微软拼音（只有中文键盘布局）时，光标位于行注释、文档注释或块注释时 WebView2 焦点窗口的实际 IME 状态切换为 `open=1, conv=1`（中文），位于代码或字符串时切换为 `open=0, conv=0`（英文）。在同时安装多个中文输入法和美式键盘（`04090409`）时，从注释切到代码不会再切到美式键盘，而是保持在中文键盘内用 Shift 切换到输入法的英文状态；从代码切回注释再切回中文状态。在讯飞输入法下也能识别其 `open=2`（中文）/ `open=1`（英文）状态，并可用默认或 Shift 快捷键稳定切换。

## 功能

- **注释 → 中文，代码 → 英文**：行注释、块注释、文档注释在进入时切换到中文；离开注释进入代码时切回英文。
- **真正操作系统输入法**：不是只改 IDE 里的图标。助手通过 IMM32 操作 WebView2 实际焦点窗口的 IME 状态，并回读结果确认后才算成功。
- **兼容多种输入法环境**：没有独立英文键盘布局时，直接切换中文 IME 的英文/中文模式；同时安装多个中文输入法和美式键盘时，切中文会切到中文键盘，切英文则保留中文键盘并用中英文快捷键切换输入法的英文状态，不会在多个输入法之间反复轮换。支持讯飞输入法的特殊状态读取；插件默认与 Shift 在讯飞下均可切换。
- **先判断语法，再切换**：字符串里的 `//`、`#`、`--` 不会被误判为注释；支持转义、原始字符串、嵌套块注释、多行字符串等常见情况。
- **尊重手动切换**：在同一个场景内（例如同一段注释中）手动切到英文后，光标在同一场景内移动不会立刻抢回输入法；离开该场景再进入时才会重新自动切换。
- **字符串策略可选**：默认把字符串当代码（英文）；可在设置中改为字符串内也使用中文，适合经常在字符串或 Python 文档字符串里写中文的用户。
- **Vim 模式联动**：Vim 处于 Normal / Visual / Command 等非插入模式时保持英文，避免 `dd`、`yy`、`/` 被中文输入法截获；进入 Insert / Replace 后重新按代码或注释场景决定中英文。
- **Git 提交消息自动中文**：点击 OpenIDEA 的 Git **提交消息** 输入框时自动切到中文；焦点回到代码编辑器后，会根据光标所在代码/注释场景恢复对应输入法。
- **状态栏图标开关**：右下角不显示文字或输入法状态，只显示插件图标。启用时显示彩色插件图标，禁用时显示同款灰色图标；点击图标切换启用/禁用，状态会持久化，悬停可查看提示。
- **命令与设置**：支持「立即按当前位置切换」「查看状态」「打开设置」；设置页提供「切换到英文」「切换到中文」按钮，点击立即切换当前输入法状态；还提供「中英文切换方式」下拉框，可选择插件默认、Shift、Control、CapsLock 或 Ctrl+Space。
- **安全边界**：助手只在当前前台应用是 OpenIDEA 时才动作，切到浏览器、聊天软件等其他应用后不会改动它们的输入法；不联网、不读取文档内容。

## 系统要求

- **Windows 10 / 11**。当前版本的切换逻辑只针对 Windows；Linux/macOS 上不会切换系统输入法。
- **OpenIDEA 0.1.63 或更新版本**（插件 API `^1.26`）。
- **无需额外运行时**：助手是原生 Rust 可执行文件（约 300 KB），只依赖 Windows 自带的系统 DLL，不需要 .NET、Python 或 Node.js。
- 至少安装一个中文输入法（如微软拼音）。如果没有独立的英文键盘布局，要使用英文模式，中文输入法自身需要支持英文模式（微软拼音默认支持）。

## 安装

发布页：<https://github.com/SunsetSail/SmartIME/releases/latest>。发布页提供：

- `smartime.openidea-0.1.2.oiplugin`：OpenIDEA 插件包（WASM，不包含本机助手）。
- `smart-ime-helper-0.1.2-win-x64.zip`：Windows 本机助手及安装脚本。
- `SHA256SUMS.txt`：上面两个文件的 SHA-256 校验值。

### 1. 安装本机助手

下载并解压 `smart-ime-helper-0.1.2-win-x64.zip`。在解压后的目录（含 `helper\` 和 `scripts\`）中执行：

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\install-helper.ps1
```

脚本会优先选择已存在于 PATH 的用户目录（例如 `%USERPROFILE%\.local\bin`），否则使用 `%LOCALAPPDATA%\Microsoft\WindowsApps`。它不会修改系统级 PATH，也不会覆盖不同内容的旧助手（除非显式传 `-Force`）。

如果不运行脚本，也可以在之后插件权限处点击 **选择可执行文件…**，手动选中解压出的 `helper\smart-ime-helper.exe`；请把它放在不会被清理的固定目录。

### 2. 安装插件

**方式 A：从 GitHub Release 安装**

在 **设置 › 插件** 的齿轮菜单选择 **从磁盘安装插件…**，选中下载的 `smartime.openidea-0.1.2.oiplugin`。

**方式 B：从源码安装 / 链接开发目录**

```powershell
openidea-plugin link
```

打开 **设置 › 插件**，在「为开发而链接」分组中找到 **Smart IME**。如果尚未授权，点击 **查看权限…** → **允许**。

也可以先在仓库根目录执行 `openidea-plugin pack . --out smartime.openidea-0.1.2.oiplugin` 打包，再通过 **从磁盘安装插件…** 选择生成的 `.oiplugin`。

> OpenIDEA 的 `process:` 权限按 PATH 解析助手，或使用你在权限项中手动选择的程序；`.oiplugin` 本身不会携带 `smart-ime-helper.exe`，所以请先完成第 1 步，或在权限处用「选择可执行文件…」手动选中助手。

### 3. 授权并确认助手路径

在 **设置 › 插件 › Smart IME** 的权限页确认以下权限为勾选状态：

| 权限 | 用途 |
| --- | --- |
| `events` | 跟随光标、编辑器焦点和设置变化，判断是否需要切换场景 |
| `events.input` | 读取系统输入法状态与 Vim 模式，用于“查看当前状态”命令和 Vim 联动 |
| `editor.read` | 读取当前文档和光标位置，判断注释/代码/字符串 |
| `storage` | 记住自动切换是否已暂停 |
| `process:smart-ime-helper` | 运行从发布页下载的 Windows 输入法助手；这是高风险权限，允许后可在权限项下方看到助手被固定的绝对路径 |

如果助手权限下没有显示路径，点击 **选择可执行文件…**，选中 `helper\smart-ime-helper.exe`（或 PATH 目录中的 `smart-ime-helper.exe`）。

如果以后重新编译或替换了助手程序，OpenIDEA 会因哈希变化拒绝启动；请在权限项处点击 **重置可执行文件 / Reset executable** 重新确认一次。

### 4. 打开受信任的项目

助手通过 `host::run_process` 启动，OpenIDEA 只允许在**受信任的项目窗口**中执行它：

- 请把文件夹作为项目打开，并在提示时选择 **信任项目**；
- **单独打开文件（LightEdit）** 或 **受限模式窗口** 中，插件会提示无法切换输入法，这是 OpenIDEA 的安全限制，不是插件故障。请将所在文件夹作为受信任项目打开。

## 使用

1. 在受信任的项目窗口中打开支持语言的文件。
2. 把光标移入注释（例如 `// 这里`、`/* 这里 */`、`/// 这里`、`# 这里`、`-- 这里`）——输入法自动变为中文。
3. 把光标移回代码或普通标识符处——输入法自动回到英文。字符串默认按代码处理，也是英文。
4. 右下角只显示插件图标：**彩色图标表示已启用，灰色图标表示已禁用**，不再显示 `中` / `EN` 文字。
5. **点击图标**可启用/禁用自动切换；悬停图标可查看当前提示，命令面板中也可以运行：
   - `Smart IME: 开启/暂停自动切换`
   - `Smart IME: 按当前位置立即切换`
   - `Smart IME: 查看当前状态`
   - `Smart IME: 切换到英文`
   - `Smart IME: 切换到中文`
   - `Smart IME: 打开设置`

### 行为细节

- **只在场景变化时触发**：停留在同一段注释或同一行代码中移动光标/打字，不会反复调用助手。
- **手动切换优先**：场景不变时，手动切换中英文后不会被立即改回。想立刻恢复自动规则，可运行「按当前位置立即切换」，或离开并重新进入该场景。
- **Shift 模式防连按**：使用 Shift 或插件默认时，自动切换后会冷却 400ms；冷却期间快速上下移动光标只合并到最终场景，不会连续发送两次 Shift。这样不会触发 OpenIDEA 的双击 Shift 全局搜索，也不会在来回移动时反复切换输入法。手动切换按钮、Vim 模式和焦点切换不受此冷却影响。
- **设置页切换按钮**：设置页的「切换到英文」「切换到中文」会直接操作当前 OpenIDEA 输入法并提示结果，即使自动切换已暂停也可用。
- **切换时机**：输入 `//`、`/*`、`#` 等注释标记后切换到中文；删除/关闭标记回到代码时切回英文。
- **提交消息输入框**：点击 Git 提交消息框（Commit 工具窗口或提交对话框）时，插件会在大约 0.3 秒内切换到中文；离开提交消息框回到代码编辑器时恢复代码场景。提交消息框内手动切换中英文后不会被反复覆盖。
- **回到 OpenIDEA 时重试**：助手在 OpenIDEA 不是前台应用时会返回 `SKIP` 并保持其他应用输入法不变；切回 OpenIDEA、重新聚焦编辑器时，插件会自动重试。
- **窗口切换**：切换到浏览器等其他应用时，插件不会强行切回；但之前的输入法模式会保留到下一次场景变化。
- **首次加载**：插件随启动或首次编辑器事件加载；如果插件是在已经打开的注释中首次激活，会先等待一次光标/焦点事件再判断（若未切换，移动一下光标或运行「按当前位置立即切换」）。

## 设置

设置位于 **设置 › 插件 › Smart IME › 通用**：

| 设置 | 默认值 | 说明 |
| --- | --- | --- |
| 启用自动切换 (`enabled`) | 开 | 关闭后不再自动切换，右下角图标变为灰色 |
| 中英文切换方式 (`switchKey`) | 插件默认 | 「插件默认」优先发送 Shift，未生效时回退到输入法模式控制；其他选项一律发送所选快捷键：Shift、Control、CapsLock 或 Ctrl+Space |
| 字符串内切换为 (`stringLanguage`) | 英文 | 选择中文后，字符串字面量（含 Python 文档字符串）也使用中文 |
| Vim 普通模式保持英文 (`respectVimMode`) | 开 | Normal / Visual / Command 等非插入模式强制英文；Insert / Replace 跟随场景 |

> 设置对话框上的 **取消** 不会应用修改。设置改动后，插件会自动按当前光标位置重新评估并切换。

设置页底部有两个直接切换按钮：**「切换到英文」** 和 **「切换到中文」**。点击后立即切换当前输入法状态并给出提示；在中文键盘下切到英文时，助手不会切换到美式键盘，而是按「中英文切换方式」切换输入法自身的英文状态。设置窗口是独立的 Tauri 窗口，按钮会作用于最近使用的项目编辑器 WebView，不会只改设置窗口自身的输入状态，也不会激活主窗口导致设置界面闪烁；微软拼音、搜狗等非讯飞输入法在设置页场景下直接使用 IMM 模式控制，其他非讯飞输入法在所选快捷键未生效时也会回退到 IMM 模式控制，因此按钮和自动切换都能可靠生效。讯飞输入法使用系统快捷键切换（在共享 WebView2 线程内临时把键盘焦点移到项目编辑器再恢复），若所选快捷键在讯飞上没有反应，请换用讯飞实际使用的快捷键，或选择「插件默认」。

## 支持的场景

内置词法规则覆盖 OpenIDEA 常见的 60 多种语言/文件类型：

| 家族 | 代表语言 |
| --- | --- |
| C 系 | C / C++ / Objective-C / Java / C# / Kotlin / Scala / Swift / Dart / Groovy / Go / D / Solidity / HLSL / WGSL / Arduino / Odin / Zig |
| Web / 脚本 | JavaScript / TypeScript / JSX / TSX / JSON / JSONC / Python / Ruby / PHP / Perl / Lua / PowerShell |
| 配置 | YAML / TOML / INI / Properties / HCL / Terraform / Nix / Dockerfile / Makefile / CMake |
| 数据 / 查询 | SQL / GraphQL / Protobuf / Prisma |
| 标记 / 样式 | HTML / XML / Vue / Svelte / Astro / CSS / SCSS / Sass / Less / Typst |
| 函数式 / 其他 | Rust / Haskell / F# / OCaml / Erlang / Clojure / Julia / R |

语言判定优先使用当前编辑器的语言 ID，未知语言再按文件扩展名回退。`Markdown`、纯文本、Diff、日志等以自然语言为主、没有明确「代码/注释二分」的文件**不参与自动切换**，避免写文档时被强制切到英文。

### 判定规则说明

- **注释**：`//`、`#`、`--`、`;`、`%` 等行注释；`/* */`、`<!-- -->`、`{- -}`、`(* *)`、`<# #>`、Lua `--[[ ]]`、Ruby `=begin … =end` 等块注释。
- **字符串**：单引号、双引号、三引号、反引号/模板字符串、Rust 原始字符串、C# 逐字字符串、Lua 长字符串等。字符串内的注释标记会按字符串处理，而不是误判。
- **语言细节**：
  - `#` 在 YAML、INI 中只有位于行首或空白后才算注释，避免把 URL 的 `#anchor` 当注释；
  - Shell 中 `${#var}`、`foo#bar` 不算注释；
  - C# 的 `///` 文档注释和 Rust 的 `//!` / `///` 都算注释；
  - Rust 的 `'a` 生命周期不会被当成未闭合字符字面量；
  - PHP 8 的 `#[Attribute]` 不会被当成 `#` 行注释。
- 这是一个**轻量词法扫描器**，不依赖语言服务器。正则表达式字面量、Heredoc、嵌在 HTML 里的 `<script>`、模板字符串 `${}` 内部等极少数嵌套语法可能达不到完整解析器的精度；遇到特殊情况可用「按当前位置立即切换」临时纠正。

## 助手如何工作

`helper/smart-ime-helper.exe` 是一个 Rust 2021 原生控制台程序（源码在 [`helper/src/main.rs`](helper/src/main.rs)，Cargo 工程在 [`helper/Cargo.toml`](helper/Cargo.toml)），使用 `x86_64-pc-windows-gnu` 目标构建且不依赖任何第三方 crate。IMM32 入口通过 `LoadLibraryW` / `GetProcAddress` 动态解析，只静态链接 `user32` 与 `kernel32`，因此无需额外安装 MinGW 或 .NET：

1. 插件调用 `smart-ime-helper.exe SWITCH EN` 或 `SWITCH ZH`；如果设置中选择了具体快捷键，会追加 `shift`、`control`、`capslock` 或 `ctrlspace` 参数。
2. 助手检查当前前台窗口所属进程；不是 OpenIDEA 就返回 `SKIP NOT_HOST <exe>`，不触碰其他应用。
3. 枚举前台 OpenIDEA 窗口的焦点子窗口（WebView2 的 `Chrome_WidgetWin_1`）以及顶层 `Tauri Window`。
4. 切到中文时，如果焦点窗口当前不是中文键盘布局，用 `WM_INPUTLANGCHANGEREQUEST` 切到已安装的中文键盘：先发给焦点子窗口，没有响应再发给顶层窗口；两者都未生效时才最多回退一次系统 `Win+Space` 语言热键，避免在多个输入法之间反复轮换。切到英文时**不切换到美式键盘**，而是保留当前中文键盘，通过中英文快捷键把输入法切到英文状态；只有当前已经是英文键盘布局时直接返回 `OK EN`。
5. 快捷键策略：未选具体选项时先发送 `Shift`；显式选择时只发送对应的 `Shift`、`Control`、`CapsLock` 或 `Ctrl+Space`。发送前检查当前焦点布局为中文、没有物理修饰键被按住且前台仍是 OpenIDEA。助手使用左 Shift / 左 Control 等具体按键，以兼容只响应物理按键的输入法。
6. 讯飞输入法的特殊处理：助手通过 Windows TSF 的 `ITfInputProcessorProfileMgr::GetActiveProfile` 识别当前活动输入法是否为讯飞；是则用 `IMC_GETOPENSTATUS` 的 `0x2` 位判断中英文（`open=2` 为中文，`open=1` 为英文，`conversion` 位不可靠），并且不再对讯飞使用 IMM 写入回退。
7. 其他输入法仍在快捷键未生效时回退到 IMM 控制（仅「插件默认」模式）：通过 `WM_IME_CONTROL`（`IMC_SETOPENSTATUS` / `IMC_SETCONVERSIONMODE`）以及 `ImmSetOpenStatus` / `ImmSetConversionStatus` 设置焦点窗口的输入状态。
8. 布局检查与回读以**实际获得焦点的子窗口线程**为准。WebView2 子窗口和顶层 Tauri 窗口可能位于不同线程并持有不同布局（例如顶层仍是中文、编辑器焦点已是美式键盘，或反过来）；不能只看顶层窗口线程。若焦点窗口使用非中文键盘布局（如美式键盘），无论是否残留旧的 IME 上下文，都按英文模式处理。
9. 设置后回读真实状态（焦点窗口线程的键盘布局、`open` / `conversion`），只有得到目标模式才输出 `OK ZH` / `OK EN`。插件只有在收到 `OK` 后才记录切换成功，不再用“命令返回成功”猜测结果。
10. 自动切换开启期间，插件通过一个常驻 helper 子进程每 300ms 查询一次 `FOCUS`。helper 使用 Windows 自带的 UI Automation 识别当前焦点元素：Git 提交消息框返回 `OK COMMIT`，代码编辑器返回 `OK EDITOR`，其他界面返回 `OK OTHER`。插件据此在进入提交消息框时切到中文，回到代码编辑器时重新按代码/注释场景评估。

### 为什么不用 OpenIDEA 自带的 `inputMethod.*` 动作？

在只有单个中文布局的 Windows 上，OpenIDEA 0.1.63/0.1.64 的 `inputMethod.switchToEnglish` 找不到英文布局时会继续使用当前中文 HKL，并尝试关闭 IME。这个动作作用于顶层 `Tauri Window`，而真正的焦点在 WebView2 子窗口；实测它返回成功但 Windows 的实际 IME 状态没有变化（即“图标变了、输入法没变”）。本插件的助手直接定位焦点子窗口并回读验证，因此解决了这个问题。

## 权限与隐私

- 插件完全在本地运行：**不联网、不读取项目之外的文件、不记录按键内容、不自动修改 Windows 设置**。
- 助手源码随本仓库公开；它只接收 `SWITCH EN|ZH|TOGGLE`、`STATUS`、`FOCUS`、`DIAG` 等命令，不包含网络或文件写入逻辑；`FOCUS` 只返回 `COMMIT` / `EDITOR` / `OTHER` 分类，不记录或输出所读取的控件名称。
- 助手仅在 OpenIDEA 为前台应用时工作；切到其他应用后不会影响其输入法。
- 如果 OpenIDEA 以管理员身份运行，助手由它启动时继承相同权限。

## 构建与测试

前置条件：

- [rustup](https://rustup.rs/) 安装的 Rust（含插件与助手两个目标：`rustup target add wasm32-wasip2 x86_64-pc-windows-gnu`）。

```powershell
# 一键运行单元测试、构建 WASM 和助手
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1

# 安装/更新助手到 PATH
powershell -ExecutionPolicy Bypass -File .\scripts\install-helper.ps1 -Force

# 可选：用官方工具校验并链接
openidea-plugin check .
openidea-plugin link
```

> 可用 PowerShell 7（`pwsh`）或 Windows PowerShell 5.1 执行这些脚本。手工构建等价命令：

```powershell
cargo test
cargo build --release --target wasm32-wasip2
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item -Force target\wasm32-wasip2\release\smart_ime.wasm dist\plugin.wasm
cargo build --release --target x86_64-pc-windows-gnu --manifest-path helper\Cargo.toml
Copy-Item -Force helper\target\x86_64-pc-windows-gnu\release\smart-ime-helper.exe helper\smart-ime-helper.exe
```

`dist/plugin.wasm` 与 `helper/smart-ime-helper.exe` 已包含在交付目录中。修改插件源码后重新运行构建，OpenIDEA 会自动检测已链接目录中的文件变化并重载；如未自动重载，在 **设置 › 插件** 中点击 **从磁盘重新加载**。构建脚本在助手源码未变化时会跳过重新编译；需要强制重建可加 `-ForceHelper`。修改助手后需重新运行 `install-helper.ps1 -Force` 并在权限处点击「重置可执行文件」。

### 调试助手

在 OpenIDEA 为前台窗口时运行：

```powershell
# 查看当前输入法布局与焦点窗口的原始 IME 状态
smart-ime-helper.exe DIAG
# 查询当前状态（只读）
smart-ime-helper.exe STATUS
# 查询当前焦点类型（COMMIT / EDITOR / OTHER，只读）
smart-ime-helper.exe FOCUS
```

`DIAG` 中的 `hkl` 是实际焦点子窗口线程的布局，`top` 是顶层窗口线程的布局；两者不一致是正常现象，切换时以 `hkl` 为准。

输出示例（窗口句柄和进程号为示意）：

```text
OK DIAG hkl=08040804 layouts=08040804 | 123456:Chrome_WidgetWin_1:pid1234:state=ZH:raw=imewnd:open=1:conv=1 | 654321:Tauri Window:pid5678:state=ZH:raw=imewnd:open=1:conv=1
```

## 目录结构

```
plugin.toml                 插件清单、命令、状态栏、权限
Cargo.toml / Cargo.lock     Rust 依赖（openidea-plugin v0.1.63 标签）
settings/general.json       设置页定义
locales/zh-CN.json          中文界面翻译
icon.svg / icon-dark.svg    插件图标（也是启用状态的彩色状态栏图标）
status-icon-off*.svg        禁用状态的灰色插件图标（浅色/深色主题）
src/lib.rs                  插件生命周期、事件状态机、命令、状态栏、助手调用
src/context.rs              多语言词法扫描与光标场景分类
helper/Cargo.toml           Windows 输入法助手 Rust 工程
helper/Cargo.lock           助手依赖锁文件（无第三方 crate）
helper/src/main.rs          Windows 输入法助手源码（Rust）
helper/smart-ime-helper.exe 构建好的助手
scripts/build.ps1           测试 + 构建插件与助手
scripts/install-helper.ps1  把助手安装到 PATH 目录
dist/plugin.wasm            构建产物
LICENSE                     MIT 许可证全文
```

## 常见问题

**插件提示无法切换输入法，或“查看当前状态”显示 `process:smart-ime-helper is not granted` / `no program was confirmed`**

先从发布页下载并安装本机助手（解压后运行 `scripts\install-helper.ps1`，或在权限处直接选择 `helper\smart-ime-helper.exe`），然后在 **设置 › 插件 › Smart IME** 中确认 `process:smart-ime-helper` 已勾选且下面显示了助手路径。如果提示哈希变化，点「重置可执行文件」。

**提示 `project is not trusted for process execution`**

当前窗口是单文件（LightEdit）或受限模式。请把文件所在的文件夹作为**受信任的项目**打开，再在项目窗口中试一次。插件在受限窗口中不会强行切换输入法。

**输入法没有切换**

可在 OpenIDEA 前台运行 `smart-ime-helper.exe DIAG`，观察焦点窗口的 `raw=imewnd:open=...:conv=...` 是否随场景变化：

- 中文模式：`open=1:conv=1`
- 英文模式：`open=0:conv=0`

若原始状态没有变化，请确认系统安装的是常见的 IMM32 兼容输入法（如微软拼音），并检查输入法设置中是否禁用了 `Shift` 切换；本助手会先尝试 IMM 控制，失败后再回退到 Shift。

**切到浏览器后输入法没有跟着变**

这是有意设计：助手只处理 OpenIDEA 前台窗口，不会改动其他应用的输入法。

**使用远程开发 / 容器**

插件/助手需要在运行 IDE 界面的本机 Windows 上工作；远程项目窗口的事件可能较慢或当前版本不支持本机助手执行，属于已知限制。

## 已知限制

- 仅支持 Windows；Linux/macOS 不切换系统输入法。
- 仅支持受信任的项目窗口；LightEdit 单文件和受限模式不切换。
- 需要中文 IME 支持被 IMM32 控制，或支持用 `Shift` 切换中/英；极少数第三方输入法（例如仅响应自定义快捷键，且不响应 IMM 的）可能无法切换。可在 `DIAG` 中确认原始状态。
- 极快的连续跨场景移动会合并事件，以最后一次光标位置为准。
- 右下角图标只表示自动切换的启用/禁用状态，不显示当前中英文输入法状态；需要查看实际输入法时可运行「Smart IME: 查看当前状态」。
- 非编辑器输入场景目前只识别 Git 提交消息框；搜索框、终端、其他对话框输入框等不处理。离开编辑器且未进入提交消息框时不会主动切回英文。
- 轻量词法扫描器对正则表达式字面量、Heredoc、HTML 内嵌脚本、模板字符串 `${}` 内部等嵌套语法可能不够精确；遇到时可使用「按当前位置立即切换」。

## 致谢

- [OpenIDEA](https://github.com/l0ng-ai/openidea) 及其插件 SDK / 文档。
- 社区 Smart Switch 插件（yClothes/openidea-smart-switch）展示了通过 IMM32 焦点子窗口控制 WebView2 输入法的思路；本插件的助手为独立重写的实现。

## License

本项目采用 [MIT License](LICENSE)。
