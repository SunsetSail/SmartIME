//! Lightweight lexical classification of the caret position.
//!
//! OpenIDEA API 1.26 does not expose the editor's syntax tree to plugins, so this
//! module scans the document prefix with a small, language-aware state machine.
//! It only needs to answer one question: is the caret in code, a comment, or a
//! string? Everything else is deliberately ignored.

use openidea_plugin::{Position, text};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Code,
    LineComment,
    BlockComment,
    String,
}

impl Kind {
    pub fn is_comment(self) -> bool {
        matches!(self, Self::LineComment | Self::BlockComment)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HashLine {
    No,
    Anywhere,
    /// `#` starts a comment only at the start of a line or after whitespace
    /// (YAML, INI). This avoids treating `url#fragment` as a comment.
    Boundary,
    /// Like `Boundary`, plus directly after shell command separators.
    Shell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    None,
    SlashStar,
    Html,
    Haskell,
    ParenStar,
    PowerShell,
    Julia,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingleQuote {
    None,
    /// A C-like character literal. Rust uses a stricter variant below because
    /// `'a` is a lifetime, not an unterminated character literal.
    Char,
    RustChar,
    /// A real single-quoted string (Python, JavaScript, SQL, …).
    String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backtick {
    None,
    Escaped,
    Raw,
}

#[derive(Clone, Copy, Debug)]
struct Style {
    slash_line: bool,
    hash_line: HashLine,
    dash_line: bool,
    semi_line: bool,
    percent_line: bool,
    block: Block,
    nested_block: bool,
    single: SingleQuote,
    double: bool,
    triple: bool,
    backtick: Backtick,
    rust_raw: bool,
    csharp_verbatim: bool,
    lua_long: bool,
    ruby_block: bool,
}

impl Style {
    fn empty() -> Self {
        Self {
            slash_line: false,
            hash_line: HashLine::No,
            dash_line: false,
            semi_line: false,
            percent_line: false,
            block: Block::None,
            nested_block: false,
            single: SingleQuote::None,
            double: false,
            triple: false,
            backtick: Backtick::None,
            rust_raw: false,
            csharp_verbatim: false,
            lua_long: false,
            ruby_block: false,
        }
    }

    fn c_like() -> Self {
        Self {
            slash_line: true,
            block: Block::SlashStar,
            single: SingleQuote::Char,
            double: true,
            ..Self::empty()
        }
    }

    fn js_like() -> Self {
        Self {
            slash_line: true,
            block: Block::SlashStar,
            single: SingleQuote::String,
            double: true,
            backtick: Backtick::Escaped,
            ..Self::empty()
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum QuoteState {
    Simple { delim: &'static [u8], escape: bool },
    CSharpVerbatim,
    RustRaw { hashes: usize },
}

/// Scanner state. It is `Copy` so the hot loop does not allocate.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Code,
    Line,
    Block {
        close: &'static [u8],
        reopen: Option<&'static [u8]>,
        depth: u32,
    },
    LuaBlock {
        level: usize,
    },
    RubyBlock,
    LuaString {
        level: usize,
    },
    Quote(QuoteState),
}

impl Mode {
    fn kind(self) -> Kind {
        match self {
            Self::Code => Kind::Code,
            Self::Line => Kind::LineComment,
            Self::Block { .. } | Self::LuaBlock { .. } | Self::RubyBlock => Kind::BlockComment,
            Self::LuaString { .. } | Self::Quote(_) => Kind::String,
        }
    }
}

fn rust_style() -> Style {
    Style {
        slash_line: true,
        block: Block::SlashStar,
        nested_block: true,
        single: SingleQuote::RustChar,
        double: true,
        rust_raw: true,
        ..Style::empty()
    }
}

fn csharp_style() -> Style {
    Style {
        triple: true,
        csharp_verbatim: true,
        ..Style::c_like()
    }
}

fn kotlin_style() -> Style {
    Style {
        triple: true,
        nested_block: true,
        ..Style::c_like()
    }
}

fn scala_style() -> Style {
    Style {
        triple: true,
        nested_block: true,
        ..Style::c_like()
    }
}

fn swift_style() -> Style {
    Style {
        triple: true,
        single: SingleQuote::None,
        ..Style::c_like()
    }
}

fn dart_style() -> Style {
    Style {
        triple: true,
        single: SingleQuote::String,
        ..Style::c_like()
    }
}

fn groovy_style() -> Style {
    Style {
        triple: true,
        single: SingleQuote::String,
        ..Style::c_like()
    }
}

fn go_style() -> Style {
    Style {
        backtick: Backtick::Raw,
        ..Style::c_like()
    }
}

fn python_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        single: SingleQuote::String,
        double: true,
        triple: true,
        ..Style::empty()
    }
}

fn ruby_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        single: SingleQuote::String,
        double: true,
        backtick: Backtick::Escaped,
        ruby_block: true,
        ..Style::empty()
    }
}

fn shell_style() -> Style {
    Style {
        hash_line: HashLine::Shell,
        single: SingleQuote::String,
        double: true,
        backtick: Backtick::Escaped,
        ..Style::empty()
    }
}

fn yaml_style() -> Style {
    Style {
        hash_line: HashLine::Boundary,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn toml_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        single: SingleQuote::String,
        double: true,
        triple: true,
        ..Style::empty()
    }
}

fn ini_style() -> Style {
    Style {
        hash_line: HashLine::Boundary,
        semi_line: true,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn sql_style() -> Style {
    Style {
        dash_line: true,
        block: Block::SlashStar,
        single: SingleQuote::String,
        double: true,
        backtick: Backtick::Raw,
        ..Style::empty()
    }
}

fn lua_style() -> Style {
    Style {
        dash_line: true,
        lua_long: true,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn haskell_style() -> Style {
    Style {
        dash_line: true,
        block: Block::Haskell,
        nested_block: true,
        single: SingleQuote::Char,
        double: true,
        ..Style::empty()
    }
}

fn html_style() -> Style {
    Style {
        block: Block::Html,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn css_style(with_slash_line: bool) -> Style {
    Style {
        slash_line: with_slash_line,
        block: Block::SlashStar,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn powershell_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        block: Block::PowerShell,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn julia_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        block: Block::Julia,
        nested_block: true,
        single: SingleQuote::Char,
        double: true,
        triple: true,
        ..Style::empty()
    }
}

fn erlang_style() -> Style {
    Style {
        percent_line: true,
        single: SingleQuote::Char,
        double: true,
        ..Style::empty()
    }
}

fn clojure_style() -> Style {
    Style {
        semi_line: true,
        double: true,
        ..Style::empty()
    }
}

fn fsharp_style() -> Style {
    Style {
        slash_line: true,
        block: Block::ParenStar,
        nested_block: true,
        single: SingleQuote::Char,
        double: true,
        triple: true,
        ..Style::empty()
    }
}

fn ocaml_style() -> Style {
    Style {
        block: Block::ParenStar,
        nested_block: true,
        single: SingleQuote::Char,
        double: true,
        ..Style::empty()
    }
}

fn php_style() -> Style {
    // `#` is intentionally not a line comment here: PHP 8 attributes start
    // with `#[`, and treating them as comments would poison whole lines.
    Style {
        slash_line: true,
        block: Block::SlashStar,
        single: SingleQuote::String,
        double: true,
        backtick: Backtick::Escaped,
        ..Style::empty()
    }
}

fn perl_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        single: SingleQuote::String,
        double: true,
        backtick: Backtick::Escaped,
        ..Style::empty()
    }
}

fn r_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        single: SingleQuote::String,
        double: true,
        backtick: Backtick::Raw,
        ..Style::empty()
    }
}

fn graphql_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        double: true,
        triple: true,
        ..Style::empty()
    }
}

fn proto_style() -> Style {
    Style {
        single: SingleQuote::String,
        ..Style::c_like()
    }
}

fn hash_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        single: SingleQuote::String,
        double: true,
        ..Style::empty()
    }
}

fn hcl_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        slash_line: true,
        block: Block::SlashStar,
        double: true,
        ..Style::empty()
    }
}

fn nix_style() -> Style {
    Style {
        hash_line: HashLine::Anywhere,
        block: Block::SlashStar,
        double: true,
        ..Style::empty()
    }
}

fn jsonc_style() -> Style {
    Style {
        slash_line: true,
        block: Block::SlashStar,
        double: true,
        ..Style::empty()
    }
}

fn json_style() -> Style {
    Style {
        double: true,
        ..Style::empty()
    }
}

fn zig_style() -> Style {
    Style {
        slash_line: true,
        single: SingleQuote::Char,
        double: true,
        ..Style::empty()
    }
}

/// Maps an editor language id to a lexical style. `None` means "unknown, try
/// the file extension". Known languages without useful comment syntax return
/// an explicit `Unsupported` variant instead.
enum LanguageLookup {
    Style(Style),
    Unsupported,
    Unknown,
}

fn style_from_language(language: &str) -> LanguageLookup {
    use LanguageLookup::{Style as S, Unknown, Unsupported};
    match language {
        "rust" => S(rust_style()),
        "csharp" => S(csharp_style()),
        "kotlin" => S(kotlin_style()),
        "scala" | "scala-script" => S(scala_style()),
        "swift" => S(swift_style()),
        "dart" => S(dart_style()),
        "groovy" => S(groovy_style()),
        "go" => S(go_style()),
        "java" => S(Style::c_like()),
        "c" | "cpp" | "objective-c" | "objective-cpp" | "arduino" | "hlsl" | "shaderlab"
        | "wgsl" | "gdshader" | "odin" | "solidity" | "d" => S(Style::c_like()),
        "javascript" | "javascriptreact" | "typescript" | "typescriptreact" | "arkts" => {
            S(Style::js_like())
        }
        "jsonc" => S(jsonc_style()),
        "json" => S(json_style()),
        "python" => S(python_style()),
        "ruby" => S(ruby_style()),
        "shellscript" => S(shell_style()),
        "yaml" | "helm-template" | "unity-yaml" => S(yaml_style()),
        "toml" => S(toml_style()),
        "ini" | "properties" | "dotenv" | "gitattributes" | "ignore" | "xcconfig" => S(ini_style()),
        "sql" => S(sql_style()),
        "lua" => S(lua_style()),
        "haskell" => S(haskell_style()),
        "html" | "xml" | "django-html" | "gohtml" | "jinja-html" | "jinja" | "razor" | "axaml"
        | "uxml" | "gsp" | "freemarker" | "erb" | "twig" | "blade" | "svelte" | "vue" | "astro" => {
            S(html_style())
        }
        "css" => S(css_style(false)),
        "scss" | "less" | "sass" => S(css_style(true)),
        "powershell" => S(powershell_style()),
        "julia" => S(julia_style()),
        "erlang" => S(erlang_style()),
        "clojure" => S(clojure_style()),
        "fsharp" | "fsharp.signature" => S(fsharp_style()),
        "ocaml" | "ocaml.interface" => S(ocaml_style()),
        "php" => S(php_style()),
        "perl" => S(perl_style()),
        "r" => S(r_style()),
        "graphql" => S(graphql_style()),
        "proto" => S(proto_style()),
        "prisma" => S(Style {
            slash_line: true,
            double: true,
            ..Style::empty()
        }),
        "zig" => S(zig_style()),
        "gleam" => S(Style {
            slash_line: true,
            double: true,
            ..Style::empty()
        }),
        "nix" => S(nix_style()),
        "hcl" | "terraform" | "terraform-vars" | "terraform-test" | "terraform-stack"
        | "terraform-deploy" | "terraform-mock" | "terraform-search" => S(hcl_style()),
        "dockerfile" | "makefile" | "cmake" => S(hash_style()),
        "typst" => S(Style {
            slash_line: true,
            block: Block::SlashStar,
            double: true,
            ..Style::empty()
        }),
        // Languages where forcing a language would be surprising or where the
        // syntax is prose rather than code/comments.
        "plaintext" | "text" | "strings" | "markdown" | "mdx" | "diff" | "log" | "http"
        | "restructuredtext" | "asciidoc" | "latex" | "gherkin" | "bat" | "asm" => Unsupported,
        _ => Unknown,
    }
}

fn style_from_extension(path: &str) -> Option<Style> {
    let file = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let language =
        match ext {
            "rs" => "rust",
            "cs" | "csx" => "csharp",
            "kt" | "kts" => "kotlin",
            "scala" | "sc" | "sbt" | "mill" => "scala",
            "swift" => "swift",
            "dart" => "dart",
            "groovy" | "gradle" | "gvy" | "gy" | "gsh" => "groovy",
            "go" => "go",
            "java" => "java",
            "c" | "h" | "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp"
            | "tpp" | "inl" | "ixx" | "cppm" | "m" | "mm" | "ino" | "hlsl" | "hlsli" | "cginc"
            | "compute" | "wgsl" | "wesl" | "gdshader" | "gdshaderinc" | "shader" | "odin"
            | "d" | "di" | "sol" => "c",
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "ets" => "javascript",
            "jsonc" | "code-workspace" | "code-snippets" | "asmdef" | "asmref" => "jsonc",
            "json" | "geojson" | "topojson" | "webmanifest" | "har" | "avsc" | "jsonl"
            | "ndjson" => "json",
            "py" | "pyi" | "pyw" => "python",
            "rb" | "rake" | "gemspec" | "ru" | "rbi" | "jbuilder" | "podspec" => "ruby",
            "sh" | "bash" | "zsh" | "ksh" | "ash" | "dash" | "bats" | "command" => "shellscript",
            "yaml" | "yml" => "yaml",
            "toml" => "toml",
            "ini" | "cfg" | "conf" | "cnf" | "inf" | "reg" | "url" | "desktop" | "service"
            | "socket" | "timer" | "properties" | "prefs" | "env" | "gitattributes" => "ini",
            "sql" | "ddl" | "dml" | "psql" | "pgsql" | "mysql" => "sql",
            "lua" | "luau" | "rockspec" => "lua",
            "hs" | "hs-boot" | "hsig" => "haskell",
            "html" | "htm" | "xhtml" | "shtml" | "xml" | "xsd" | "xsl" | "xslt" | "svg"
            | "plist" | "csproj" | "fsproj" | "vbproj" | "esproj" | "sqlproj" | "vcxproj"
            | "dcproj" | "shproj" | "slnx" | "props" | "targets" | "nuspec" | "xaml" | "resx"
            | "wsdl" | "fxml" | "iml" | "jnlp" | "rss" | "atom" | "xliff" | "xlf"
            | "storyboard" | "xib" | "tld" | "pom" | "vue" | "svelte" | "astro" | "djhtml"
            | "gohtml" | "ftl" | "ftlh" | "ftlx" | "erb" | "rhtml" | "twig" | "blade" => "html",
            "css" | "pcss" | "postcss" | "uss" => "css",
            "scss" => "scss",
            "less" => "less",
            "sass" => "sass",
            "ps1" | "psm1" | "psd1" | "pssc" | "psrc" => "powershell",
            "jl" => "julia",
            "erl" | "hrl" | "escript" => "erlang",
            "clj" | "cljs" | "cljc" | "cljd" | "edn" | "bb" => "clojure",
            "fs" | "fsx" | "fsi" => "fsharp",
            "ml" | "mli" | "mll" | "mly" => "ocaml",
            "php" | "phtml" | "php3" | "php4" | "php5" | "phps" | "phpt" => "php",
            "pl" | "pm" | "pod" | "psgi" | "cgi" => "perl",
            "r" | "rprofile" => "r",
            "graphql" | "graphqls" | "gql" => "graphql",
            "proto" | "txtpb" | "textproto" | "pbtxt" | "textpb" => "proto",
            "prisma" => "prisma",
            "zig" | "zon" => "zig",
            "gleam" => "gleam",
            "nix" => "nix",
            "hcl" | "nomad" | "pkr.hcl" | "tf" | "tfvars" | "tofu" | "tfdeploy" | "tfmock"
            | "tfquery" | "tfcomponent" | "tftest" => "hcl",
            "dockerfile" | "containerfile" => "dockerfile",
            "mk" | "mak" | "make" => "makefile",
            "cmake" => "cmake",
            "typ" => "typst",
            _ => return None,
        };
    match style_from_language(language) {
        LanguageLookup::Style(style) => Some(style),
        LanguageLookup::Unsupported | LanguageLookup::Unknown => None,
    }
}

fn style_for(language: &str, path: &str) -> Option<Style> {
    let language = language.trim().to_ascii_lowercase();
    if !language.is_empty() {
        match style_from_language(&language) {
            LanguageLookup::Style(style) => return Some(style),
            LanguageLookup::Unsupported => return None,
            LanguageLookup::Unknown => {}
        }
    }
    style_from_extension(path)
}

fn hash_starts_comment(kind: HashLine, bytes: &[u8], i: usize) -> bool {
    if bytes[i] != b'#' {
        return false;
    }
    match kind {
        HashLine::No => false,
        HashLine::Anywhere => true,
        HashLine::Boundary => i == 0 || bytes[i - 1].is_ascii_whitespace(),
        HashLine::Shell => {
            i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b';' | b'|' | b'&' | b'(' | b')')
        }
    }
}

fn lua_long_open(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut j = start + 1;
    let mut level = 0;
    while bytes.get(j) == Some(&b'=') {
        level += 1;
        j += 1;
    }
    (bytes.get(j) == Some(&b'[')).then_some((level, j + 1 - start))
}

fn lua_long_close(bytes: &[u8], i: usize, level: usize) -> bool {
    if bytes.get(i) != Some(&b']') {
        return false;
    }
    for offset in 0..level {
        if bytes.get(i + 1 + offset) != Some(&b'=') {
            return false;
        }
    }
    bytes.get(i + 1 + level) == Some(&b']')
}

fn ruby_block_start(bytes: &[u8], i: usize) -> bool {
    let at_line_start = i == 0 || bytes[i - 1] == b'\n';
    let starts = bytes[i..].starts_with(b"=begin")
        && bytes.get(i + 6).is_none_or(|c| c.is_ascii_whitespace());
    at_line_start && starts
}

fn rust_raw_open(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        return None;
    }
    let mut j = i;
    if matches!(bytes.get(j), Some(b'b') | Some(b'c')) {
        j += 1;
    }
    if bytes.get(j) != Some(&b'r') {
        return None;
    }
    j += 1;
    let mut hashes = 0;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    (bytes.get(j) == Some(&b'"')).then_some((j + 1, hashes))
}

/// Scans a character literal at `bytes[i] == b'\''`. Returns the index after
/// the closing quote. `strict` is used for Rust, where a lifetime like `'a`
/// must not consume text up to a later quote.
fn char_literal_end(bytes: &[u8], i: usize, end: usize, strict: bool) -> Option<usize> {
    if bytes.get(i) != Some(&b'\'') {
        return None;
    }
    let mut j = i + 1;
    if j >= end || bytes[j] == b'\n' || bytes[j] == b'\'' {
        return None;
    }
    if bytes[j] == b'\\' {
        j += 1;
        if j >= end {
            return None;
        }
        match bytes[j] {
            b'u' if bytes.get(j + 1) == Some(&b'{') => {
                j += 2;
                while j < end && bytes[j] != b'}' && bytes[j] != b'\n' {
                    j += 1;
                }
                if bytes.get(j) != Some(&b'}') {
                    return None;
                }
                j += 1;
            }
            b'x' => {
                j += 1;
                let mut digits = 0;
                while j < end && digits < 2 && bytes[j].is_ascii_hexdigit() {
                    j += 1;
                    digits += 1;
                }
                if digits == 0 {
                    return None;
                }
            }
            _ => {
                let rest = std::str::from_utf8(&bytes[j..end]).ok()?;
                let ch = rest.chars().next()?;
                j += ch.len_utf8();
                if !strict {
                    while j < end && (b'0'..=b'7').contains(&bytes[j]) {
                        j += 1;
                    }
                }
            }
        }
        if bytes.get(j) == Some(&b'\'') {
            return Some(j + 1);
        }
        if strict {
            return None;
        }
    } else {
        let rest = std::str::from_utf8(&bytes[j..end]).ok()?;
        let ch = rest.chars().next()?;
        j += ch.len_utf8();
        if bytes.get(j) == Some(&b'\'') {
            return Some(j + 1);
        }
        if strict {
            return None;
        }
        // C accepts multi-character literals such as 'abc'; keep scanning a
        // short distance for the closing quote.
        let limit = (i + 16).min(end);
        while j < limit {
            match bytes[j] {
                b'\n' => return None,
                b'\\' => j += 2,
                b'\'' => return Some(j + 1),
                _ => j += 1,
            }
        }
        return None;
    }
    if bytes.get(j) == Some(&b'\'') {
        Some(j + 1)
    } else if strict {
        None
    } else {
        let limit = (i + 16).min(end);
        while j < limit {
            match bytes[j] {
                b'\n' => return None,
                b'\\' => j += 2,
                b'\'' => return Some(j + 1),
                _ => j += 1,
            }
        }
        None
    }
}

type BlockOpen = (&'static [u8], &'static [u8], Option<&'static [u8]>);

fn block_open(block: Block) -> Option<BlockOpen> {
    match block {
        Block::None => None,
        Block::SlashStar => Some((b"/*", b"*/", Some(b"/*"))),
        Block::Html => Some((b"<!--", b"-->", None)),
        Block::Haskell => Some((b"{-", b"-}", Some(b"{-"))),
        Block::ParenStar => Some((b"(*", b"*)", Some(b"(*"))),
        Block::PowerShell => Some((b"<#", b"#>", None)),
        Block::Julia => Some((b"#=", b"=#", Some(b"#="))),
    }
}

fn scan(bytes: &[u8], style: Style, end: usize) -> Kind {
    let end = end.min(bytes.len());
    let mut i = 0usize;
    let mut mode = Mode::Code;
    while i < end {
        match mode {
            Mode::Code => {
                if bytes[i] == b'\n' {
                    i += 1;
                    continue;
                }
                if style.ruby_block && ruby_block_start(bytes, i) {
                    mode = Mode::RubyBlock;
                    i += b"=begin".len();
                    continue;
                }
                if style.lua_long {
                    if bytes[i] == b'-'
                        && bytes.get(i + 1) == Some(&b'-')
                        && let Some((level, len)) = lua_long_open(bytes, i + 2)
                    {
                        mode = Mode::LuaBlock { level };
                        i += 2 + len;
                        continue;
                    }
                    if bytes[i] == b'['
                        && let Some((level, len)) = lua_long_open(bytes, i)
                    {
                        mode = Mode::LuaString { level };
                        i += len;
                        continue;
                    }
                }
                if let Some((open, close, reopen)) = block_open(style.block)
                    && bytes[i..].starts_with(open)
                {
                    mode = Mode::Block {
                        close,
                        reopen: if style.nested_block { reopen } else { None },
                        depth: 1,
                    };
                    i += open.len();
                    continue;
                }
                if style.slash_line && bytes[i..].starts_with(b"//") {
                    mode = Mode::Line;
                    i += 2;
                    continue;
                }
                if style.dash_line && bytes[i..].starts_with(b"--") {
                    mode = Mode::Line;
                    i += 2;
                    continue;
                }
                if style.semi_line && bytes[i] == b';' {
                    mode = Mode::Line;
                    i += 1;
                    continue;
                }
                if style.percent_line && bytes[i] == b'%' {
                    mode = Mode::Line;
                    i += 1;
                    continue;
                }
                if hash_starts_comment(style.hash_line, bytes, i) {
                    mode = Mode::Line;
                    i += 1;
                    continue;
                }
                if style.triple {
                    if bytes[i..].starts_with(b"\"\"\"") {
                        mode = Mode::Quote(QuoteState::Simple {
                            delim: b"\"\"\"",
                            escape: true,
                        });
                        i += 3;
                        continue;
                    }
                    if style.single == SingleQuote::String && bytes[i..].starts_with(b"'''") {
                        mode = Mode::Quote(QuoteState::Simple {
                            delim: b"'''",
                            escape: true,
                        });
                        i += 3;
                        continue;
                    }
                }
                if style.csharp_verbatim && bytes[i] == b'@' && bytes.get(i + 1) == Some(&b'"') {
                    mode = Mode::Quote(QuoteState::CSharpVerbatim);
                    i += 2;
                    continue;
                }
                if style.rust_raw
                    && let Some((content_start, hashes)) = rust_raw_open(bytes, i)
                {
                    mode = Mode::Quote(QuoteState::RustRaw { hashes });
                    i = content_start;
                    continue;
                }
                if style.backtick != Backtick::None && bytes[i] == b'`' {
                    mode = Mode::Quote(QuoteState::Simple {
                        delim: b"`",
                        escape: style.backtick == Backtick::Escaped,
                    });
                    i += 1;
                    continue;
                }
                if style.double && bytes[i] == b'"' {
                    mode = Mode::Quote(QuoteState::Simple {
                        delim: b"\"",
                        escape: true,
                    });
                    i += 1;
                    continue;
                }
                if bytes[i] == b'\'' {
                    match style.single {
                        SingleQuote::String => {
                            mode = Mode::Quote(QuoteState::Simple {
                                delim: b"'",
                                escape: true,
                            });
                            i += 1;
                            continue;
                        }
                        SingleQuote::Char | SingleQuote::RustChar => {
                            if let Some(after) = char_literal_end(
                                bytes,
                                i,
                                end,
                                style.single == SingleQuote::RustChar,
                            ) {
                                i = after;
                                continue;
                            }
                        }
                        SingleQuote::None => {}
                    }
                }
                i += 1;
            }
            Mode::Line => {
                if let Some(pos) = bytes[i..end].iter().position(|&b| b == b'\n') {
                    i += pos + 1;
                    mode = Mode::Code;
                } else {
                    i = end;
                }
            }
            Mode::Block {
                close,
                reopen,
                depth,
            } => {
                if let Some(reopen) = reopen
                    && bytes[i..].starts_with(reopen)
                {
                    mode = Mode::Block {
                        close,
                        reopen: Some(reopen),
                        depth: depth + 1,
                    };
                    i += reopen.len();
                    continue;
                }
                if bytes[i..].starts_with(close) {
                    if depth <= 1 {
                        mode = Mode::Code;
                    } else {
                        mode = Mode::Block {
                            close,
                            reopen,
                            depth: depth - 1,
                        };
                    }
                    i += close.len();
                    continue;
                }
                i += 1;
            }
            Mode::LuaBlock { level } => {
                if lua_long_close(bytes, i, level) {
                    i += 2 + level;
                    mode = Mode::Code;
                } else {
                    i += 1;
                }
            }
            Mode::LuaString { level } => {
                if lua_long_close(bytes, i, level) {
                    i += 2 + level;
                    mode = Mode::Code;
                } else {
                    i += 1;
                }
            }
            Mode::RubyBlock => loop {
                if i >= end {
                    break;
                }
                let line_end = bytes[i..end]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(end, |p| i + p);
                if bytes[i..line_end].starts_with(b"=end") {
                    i = if line_end < end { line_end + 1 } else { end };
                    mode = Mode::Code;
                    break;
                }
                if line_end >= end {
                    i = end;
                    break;
                }
                i = line_end + 1;
            },
            Mode::Quote(quote) => match quote {
                QuoteState::Simple { delim, escape } => {
                    if escape && bytes[i] == b'\\' {
                        i = (i + 2).min(end);
                        continue;
                    }
                    if bytes[i..].starts_with(delim) {
                        i += delim.len();
                        mode = Mode::Code;
                    } else {
                        i += 1;
                    }
                }
                QuoteState::CSharpVerbatim => {
                    if bytes[i] == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            i += 2;
                        } else {
                            i += 1;
                            mode = Mode::Code;
                        }
                    } else {
                        i += 1;
                    }
                }
                QuoteState::RustRaw { hashes } => {
                    if bytes[i] == b'"' && (1..=hashes).all(|off| bytes.get(i + off) == Some(&b'#'))
                    {
                        i += 1 + hashes;
                        mode = Mode::Code;
                    } else {
                        i += 1;
                    }
                }
            },
        }
    }
    mode.kind()
}

/// Classifies the caret at zero-based `caret` (UTF-16 columns) in `text`.
/// Returns `None` when the language has no useful code/comment handling.
pub fn classify(language: &str, path: &str, text: &str, caret: Position) -> Option<Kind> {
    let style = style_for(language, path)?;
    let byte = text::offset(text, caret)?;
    Some(scan(text.as_bytes(), style, byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    // U+2041 is used as an unambiguous caret marker in test documents.
    fn check(language: &str, path: &str, marked: &str) -> Option<Kind> {
        let (before, after) = marked
            .split_once('⁁')
            .expect("test text needs a caret marker");
        let text = format!("{before}{after}");
        let caret = text::position(&text, before.len());
        classify(language, path, &text, caret)
    }

    fn assert_kind(language: &str, path: &str, marked: &str, expected: Kind) {
        assert_eq!(
            check(language, path, marked),
            Some(expected),
            "{language}: {marked:?}"
        );
    }

    #[test]
    fn csharp_comments_code_strings_and_verbatim_strings() {
        assert_kind("csharp", "A.cs", "// 注释⁁内容", Kind::LineComment);
        assert_kind("csharp", "A.cs", "// 注释\n⁁var x = 1;", Kind::Code);
        assert_kind("csharp", "A.cs", "/* 块注释 ⁁内容 */", Kind::BlockComment);
        assert_kind("csharp", "A.cs", "/* 块注释 */ ⁁var x = 1;", Kind::Code);
        assert_kind("csharp", "A.cs", "var s = \"// ⁁不是注释\";", Kind::String);
        assert_kind(
            "csharp",
            "A.cs",
            "var s = \"// 不是注释\"; ⁁var x = 2;",
            Kind::Code,
        );
        assert_kind(
            "csharp",
            "A.cs",
            "/// <summary>⁁文档</summary>",
            Kind::LineComment,
        );
        assert_kind(
            "csharp",
            "A.cs",
            "var s = @\"C:\\dir\\\"; // ⁁注释",
            Kind::LineComment,
        );
        assert_kind(
            "csharp",
            "A.cs",
            "var s = \"\"\"\n// ⁁raw\n\"\"\";",
            Kind::String,
        );
    }

    #[test]
    fn rust_handles_nested_blocks_raw_strings_chars_and_lifetimes() {
        assert_kind("rust", "lib.rs", "// 注释⁁内容", Kind::LineComment);
        assert_kind(
            "rust",
            "lib.rs",
            "/* 外层 /* 内层 */ ⁁仍注释 */",
            Kind::BlockComment,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "/* 外层 /* 内层 */ */ ⁁fn main() {}",
            Kind::Code,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "let s = r#\"// ⁁不是注释\"#;",
            Kind::String,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "let s = r#\"// 不是注释\"#; ⁁let y = 2;",
            Kind::Code,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "let c = '/' ; // ⁁注释",
            Kind::LineComment,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "fn f<'a>(x: &'a str) {} // ⁁注释",
            Kind::LineComment,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "fn f<'a>(x: &'a str) -> &'a str { ⁁x }",
            Kind::Code,
        );
        assert_kind(
            "rust",
            "lib.rs",
            "let s = \"http://⁁example.com\";",
            Kind::String,
        );
    }

    #[test]
    fn javascript_and_typescript() {
        assert_kind(
            "javascript",
            "a.js",
            "const s = \"// ⁁not a comment\";",
            Kind::String,
        );
        assert_kind(
            "typescript",
            "a.ts",
            "const s = `/* ⁁not */`;",
            Kind::String,
        );
        assert_kind(
            "typescript",
            "a.ts",
            "const x = 1; // ⁁注释",
            Kind::LineComment,
        );
        assert_kind(
            "typescript",
            "a.ts",
            "const x = 1; /* ⁁注释 */",
            Kind::BlockComment,
        );
        assert_kind(
            "typescript",
            "a.ts",
            "const r = 1 / 2; // ⁁注释",
            Kind::LineComment,
        );
    }

    #[test]
    fn python_and_toml_hash_comments() {
        assert_kind("python", "a.py", "x = 1  # ⁁注释", Kind::LineComment);
        assert_kind("python", "a.py", "x = \"# ⁁不是注释\"", Kind::String);
        assert_kind("python", "a.py", "\"\"\"文档⁁字符串\"\"\"", Kind::String);
        assert_kind("python", "a.py", "x = 1\n# 注释\n⁁x = 2", Kind::Code);
        assert_kind(
            "toml",
            "a.toml",
            "key = \"value\" # ⁁注释",
            Kind::LineComment,
        );
        assert_kind("toml", "a.toml", "key = \"# ⁁not\"", Kind::String);
    }

    #[test]
    fn yaml_shell_and_ini_require_a_comment_boundary() {
        assert_kind(
            "yaml",
            "a.yml",
            "url: https://example.com/#⁁anchor",
            Kind::Code,
        );
        assert_kind("yaml", "a.yml", "key: value # ⁁注释", Kind::LineComment);
        assert_kind("shellscript", "a.sh", "echo ${#⁁var}", Kind::Code);
        assert_kind("shellscript", "a.sh", "echo foo#⁁bar", Kind::Code);
        assert_kind("shellscript", "a.sh", "echo hi # ⁁注释", Kind::LineComment);
        assert_kind("ini", "a.ini", "key=value ; ⁁注释", Kind::LineComment);
        assert_kind("ini", "a.ini", "url=https://x/#⁁y", Kind::Code);
    }

    #[test]
    fn sql_lua_and_haskell() {
        assert_kind("sql", "a.sql", "select '-- ⁁not a comment';", Kind::String);
        assert_kind("sql", "a.sql", "-- ⁁注释\nselect 1;", Kind::LineComment);
        assert_kind("sql", "a.sql", "/* ⁁注释 */ select 1;", Kind::BlockComment);
        assert_kind("lua", "a.lua", "local s = [[ -- ⁁not ]]", Kind::String);
        assert_kind("lua", "a.lua", "--[[ 块⁁注释 ]]", Kind::BlockComment);
        assert_kind("lua", "a.lua", "--[=[ 块⁁注释 ]=]", Kind::BlockComment);
        assert_kind("lua", "a.lua", "-- ⁁行注释", Kind::LineComment);
        assert_kind(
            "haskell",
            "a.hs",
            "{- 外层 {- ⁁内层 -} 外层 -}",
            Kind::BlockComment,
        );
        assert_kind(
            "haskell",
            "a.hs",
            "{- 注释 -} ⁁main = putStrLn \"hi\"",
            Kind::Code,
        );
    }

    #[test]
    fn markup_and_css() {
        assert_kind("html", "a.html", "<!-- ⁁注释 -->", Kind::BlockComment);
        assert_kind(
            "html",
            "a.html",
            "<a href=\"// ⁁example.com\">x</a>",
            Kind::String,
        );
        assert_kind("html", "a.html", "<!-- 注释 --> ⁁<div>x</div>", Kind::Code);
        assert_kind(
            "css",
            "a.css",
            "a { /* ⁁注释 */ color: red; }",
            Kind::BlockComment,
        );
        assert_kind(
            "css",
            "a.css",
            "a { // ⁁not a comment\n color: red; }",
            Kind::Code,
        );
        assert_kind(
            "scss",
            "a.scss",
            "a { // ⁁注释\n color: red; }",
            Kind::LineComment,
        );
    }

    #[test]
    fn ruby_doc_blocks_and_php_attributes() {
        assert_kind(
            "ruby",
            "a.rb",
            "=begin\n注释⁁内容\n=end\nputs 1",
            Kind::BlockComment,
        );
        assert_kind("ruby", "a.rb", "=begin\n注释\n=end\n⁁puts 1", Kind::Code);
        assert_kind("php", "a.php", "#[Attribute] // ⁁注释", Kind::LineComment);
        assert_kind("php", "a.php", "#[⁁Attribute]", Kind::Code);
    }

    #[test]
    fn unsupported_and_unknown_languages() {
        assert_eq!(check("markdown", "README.md", "<!-- ⁁x -->"), None);
        assert_eq!(check("plaintext", "a.txt", "// ⁁x"), None);
        assert_eq!(check("unknown-new-language", "a.txt", "// ⁁x"), None);
        assert_eq!(
            check("unknown-new-language", "a.rs", "// ⁁x"),
            Some(Kind::LineComment)
        );
    }

    #[test]
    fn caret_coordinates_are_utf16() {
        // Emoji occupies two UTF-16 units; the caret after it must still point
        // at the comment marker rather than one code unit too early.
        let text = "// 😀 注释";
        assert_eq!(
            classify("rust", "lib.rs", text, Position::new(0, 5)),
            Some(Kind::LineComment)
        );
    }
}
