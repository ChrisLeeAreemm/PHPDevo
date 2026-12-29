//! 构建输出的语义分类：Composer / PHP CLI 把进度条、警告、错误都写到 stderr，
//! 不能按 `stream == "err"` 直接标成错误。这里把每一行输出归类为稳定的语义标签，
//! 事件（`scaffold://output`）与任务快照（`log_tail`）携带同一套标签给前端渲染。

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// 构建输出行的语义标签（序列化为 snake_case 字符串）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputTag {
    /// 普通信息（标准输出默认）
    Info,
    /// 进度条（Composer 的 `85/100 [====>---] 85%` 等，绝不判为错误）
    Progress,
    /// 正在下载依赖包
    Download,
    /// 正在安装 / 升级 / 卸载 / 解压依赖
    Install,
    /// 生成自动加载、写入锁文件、加载仓库等配置类步骤
    Config,
    /// 成功信息（如 `Created project in ...`）
    Success,
    /// 提醒（Notice / 未匹配任何规则的 stderr 行默认归此类，避免误标错误）
    Notice,
    /// 警告（Warning / Deprecated / 警告）
    Warn,
    /// 错误（明确的失败原因、异常、PHP/Composer 错误格式）
    Error,
    /// 致命失败（Fatal error / Parse error / Uncaught / 段错误）
    Fail,
}

/// 结构化的一条构建输出（标签 + 文本）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScaffoldLogLine {
    pub tag: OutputTag,
    pub text: String,
}

/// 去掉 ANSI 转义序列（CSI `ESC [ ... <final>` 与 OSC `ESC ] ... BEL`）。
/// 非 ASCII 字节（UTF-8 多字节序列 ≥ 0x80）原样保留，不会破坏中文。
pub fn strip_ansi(input: &str) -> String {
    if !input.contains('\u{1b}') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            // CSI：ESC '[' 参数/中间字节 (0x20..=0x3F) 直到终止字节 (0x40..=0x7E)
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                let mut j = i + 2;
                while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                i = if j < bytes.len() { j + 1 } else { bytes.len() };
                continue;
            }
            // OSC：ESC ']' ... BEL
            if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                let mut j = i + 2;
                while j < bytes.len() && bytes[j] != 0x07 {
                    j += 1;
                }
                i = if j < bytes.len() { j + 1 } else { bytes.len() };
                continue;
            }
            // 其它两字节转义（如 ESC c）或孤立 ESC：整体丢弃
            i += if i + 1 < bytes.len() { 2 } else { 1 };
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn contains_any(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

/// 纯进度条行：`85/100 [=========>-------]  85%`、`0/109 [>---...] 0%`、`[====] 100%`。
/// 必须整行只有进度信息：Composer 有时把错误追加在同一行末尾
/// （`  85/109 [=====>---] 85%    Failed to download ...: Permission denied`），
/// 这种行不能被进度规则吞掉，应继续匹配错误规则。
fn is_progress(trimmed: &str) -> bool {
    static COUNTED: OnceLock<Regex> = OnceLock::new();
    static BAR: OnceLock<Regex> = OnceLock::new();
    let counted = COUNTED.get_or_init(|| {
        Regex::new(r"^\s*\d+\s*/\s*\d+\s*\[[^\]]*\]\s*\d*\s*%?\s*$").expect("进度正则")
    });
    if counted.is_match(trimmed) {
        return true;
    }
    let bar = BAR.get_or_init(|| {
        Regex::new(r"^\s*\[\s*[=#>\-. ]{6,}\s*\]\s*\d+\s*%\s*$").expect("进度条正则")
    });
    bar.is_match(trimmed)
}

/// 致命失败：PHP Fatal error / Parse error / Uncaught / 段错误。
fn is_fail(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "fatal error",
            "parse error",
            "uncaught",
            "segmentation fault",
        ],
    )
}

/// 显式警告前缀：优先于「错误」规则（如 `Warning: ... could not be opened` 仍属于警告）。
fn is_explicit_warn(lower: &str) -> bool {
    lower.starts_with("warning:")
        || lower.starts_with("php warning:")
        || lower.starts_with("[warning]")
        || lower.starts_with("warning ")
        || lower.starts_with("deprecated:")
        || lower.starts_with("deprecated ")
        || lower.starts_with("php deprecated:")
        || lower.starts_with("warn  ")
        || lower.starts_with("警告")
        || lower.contains("<warning>")
        || lower.contains("deprecated:")
}

/// 明确的错误行（不包含「stderr 默认」这一兜底）。
fn is_error(trimmed: &str, lower: &str) -> bool {
    static IN_LINE: OnceLock<Regex> = OnceLock::new();
    const NEEDLES: &[&str] = &[
        "failed to download",
        "failed to open stream",
        "permission denied",
        "could not be written to",
        "could not be downloaded",
        "could not be saved to",
        "could not be found",
        "could not find package",
        "could not be resolved",
        "could not be ",
        "file could not be",
        "failed to extract",
        "failed to ",
        "the checksum verification",
        "does not exist",
        "no such file or directory",
        "not writable",
    ];
    if contains_any(lower, NEEDLES) {
        return true;
    }
    // Composer / Symfony 异常摘要行：`[RuntimeException]`、`[Composer\Downloader\TransportException]`
    if trimmed.starts_with('[') && lower.contains("exception]") {
        return true;
    }
    // Composer 定位行：`In CurlDownloader.php line 1130:`
    let in_line = IN_LINE
        .get_or_init(|| Regex::new(r"(?i)^in\s+.+\s+line\s+\d+\s*:?\s*$").expect("定位行正则"));
    if in_line.is_match(trimmed) {
        return true;
    }
    // `Error: ...` / `ERROR: ...` / Laravel `ERROR  ...`
    lower.starts_with("error:")
        || lower.starts_with("error!")
        || lower.starts_with("error  ")
        || lower == "error"
}

/// 非前缀式警告：`Deprecation warning:`、`<warning>`、含「警告」等。
fn is_warn(lower: &str) -> bool {
    lower.contains("warning:")
        || lower.contains("<warning>")
        || lower.contains("deprecated:")
        || lower.contains("警告")
}

/// 显式提醒：Notice / Note / Reminder / 提示 / 提醒。
fn is_notice(lower: &str) -> bool {
    [
        "notice:",
        "php notice:",
        "note:",
        "reminder:",
        "提示：",
        "提示:",
        "提醒：",
        "提醒:",
        "[notice]",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
}

/// 成功信息：`Created project in ...`、`No security vulnerability advisories found`、
/// `Successfully ...` / `Finished ...` 以及自有中文文案中的「成功」。
fn is_success(lower: &str) -> bool {
    lower.starts_with("created project in ")
        || lower.starts_with("successfully")
        || lower.starts_with("finished")
        || lower.contains("no security vulnerability advisories found")
        || lower.contains("成功")
}

/// 去掉 `- ` 列表前缀后的内容（Composer 的 `  - Installing x` / `  - Downloading x`）。
fn strip_bullet(s: &str) -> &str {
    s.strip_prefix("- ")
        .or_else(|| s.strip_prefix('-'))
        .map(str::trim_start)
        .unwrap_or(s)
}

/// 下载：`- Downloading foo/bar (v1.0)`、`Downloading ...`、`正在下载`。
fn is_download(lower: &str) -> bool {
    let body = strip_bullet(lower);
    body.starts_with("downloading ") || body == "downloading" || lower.contains("正在下载")
}

/// 安装：`- Installing ...`、`- Upgrading ...`、`- Removing ...`、`- Symlinking ...`、
/// 含 `Extracting archive` / `正在安装`。
fn is_install(lower: &str) -> bool {
    let body = strip_bullet(lower);
    [
        "installing ",
        "upgrading ",
        "downgrading ",
        "removing ",
        "symlinking ",
    ]
    .iter()
    .any(|p| body.starts_with(p))
        || lower.contains("extracting archive")
        || lower.contains("正在安装")
        || lower.contains("正在卸载")
}

/// 配置类步骤：生成自动加载、写锁文件、加载仓库、写入配置/`.env`。
fn is_config(lower: &str) -> bool {
    lower.starts_with("generating ")
        || lower.starts_with("writing lock file")
        || lower.starts_with("loading composer repositories")
        || lower.contains("正在写入配置")
        || lower.contains("写入 .env")
        || lower.contains("写入.env")
        || lower.contains("写入配置")
}

/// 对一行输出做语义分类（纯函数；`stream` 为 `"out"` 或 `"err"`）。
///
/// 规则顺序：进度 → 失败 → 显式警告 → 错误 → 警告 → 提醒 → 成功 → 下载 → 安装 → 配置 → 默认。
/// 默认：`out` 行为 `Info`；未匹配任何规则的 `err` 行归 `Notice`（绝不默认当错误）。
/// 空白行一律 `Info`。
pub fn classify_line(stream: &str, line: &str) -> OutputTag {
    let clean = strip_ansi(line);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return OutputTag::Info;
    }
    if is_progress(trimmed) {
        return OutputTag::Progress;
    }
    let lower = trimmed.to_lowercase();
    if is_fail(&lower) {
        return OutputTag::Fail;
    }
    if is_explicit_warn(&lower) {
        return OutputTag::Warn;
    }
    if is_error(trimmed, &lower) {
        return OutputTag::Error;
    }
    if is_warn(&lower) {
        return OutputTag::Warn;
    }
    if is_notice(&lower) {
        return OutputTag::Notice;
    }
    if is_success(&lower) {
        return OutputTag::Success;
    }
    if is_download(&lower) {
        return OutputTag::Download;
    }
    if is_install(&lower) {
        return OutputTag::Install;
    }
    if is_config(&lower) {
        return OutputTag::Config;
    }
    if stream == "err" {
        OutputTag::Notice
    } else {
        OutputTag::Info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_bars_are_progress_even_on_stderr() {
        for line in [
            "  85/100 [=========>-------]  85%",
            " 0/109 [>---------------------------]   0%",
            " 10/10 [============================] 100%",
            "109/109 [============================] 100%",
            "[==========] 100%",
            "\u{1b}[32m  85/100 [=========>-------]  85%\u{1b}[39m",
        ] {
            assert_eq!(
                classify_line("err", line),
                OutputTag::Progress,
                "进度条行不应判为错误: {line}"
            );
            assert_eq!(classify_line("out", line), OutputTag::Progress);
        }
    }

    #[test]
    fn progress_like_package_names_are_not_progress() {
        assert_eq!(
            classify_line("err", "  - Downloading laravel/tinker (v3.2.0)"),
            OutputTag::Download
        );
        assert_eq!(
            classify_line("out", "  [100/109] Installing foo/bar"),
            OutputTag::Info
        );
    }

    #[test]
    fn progress_line_with_appended_error_is_classified_as_error() {
        let combined = " 103/109 [====================>-------]  94%    Failed to download phpunit/phpunit from dist: The \"https://codeload.github.com/sebastianbergmann/phpunit/legacy.zip/01ef\" file could not be written to D:\\tmp\\x.zip: Failed to open stream: Permission denied";
        assert_eq!(classify_line("err", combined), OutputTag::Error);
        let combined_warn = "  85/109 [=========>-------]  85%    Deprecated: something";
        assert_eq!(classify_line("err", combined_warn), OutputTag::Warn);
    }

    #[test]
    fn composer_download_and_install_lines() {
        assert_eq!(
            classify_line("err", "  - Downloading laravel/tinker (v3.2.0)"),
            OutputTag::Download
        );
        assert_eq!(
            classify_line(
                "err",
                "Downloading https://repo.packagist.org/p2/laravel/framework.json"
            ),
            OutputTag::Download
        );
        assert_eq!(
            classify_line(
                "err",
                "  - Installing laravel/framework (v11.6.1): Extracting archive"
            ),
            OutputTag::Install
        );
        assert_eq!(
            classify_line("out", "Installing laravel/laravel (v11.6.1)"),
            OutputTag::Install
        );
        assert_eq!(
            classify_line("out", "  - Upgrading symfony/console (v6.0.0 -> v6.4.0)"),
            OutputTag::Install
        );
        assert_eq!(
            classify_line("out", "  - Removing foo/bar (v1.0.0)"),
            OutputTag::Install
        );
        assert_eq!(
            classify_line("out", "  - Symlinking ./packages/foo"),
            OutputTag::Install
        );
        // 包名里含 deprecation 不得误判为「警告」
        assert_eq!(
            classify_line(
                "err",
                "  - Downloading symfony/deprecation-contracts (v3.5.1)"
            ),
            OutputTag::Download
        );
        assert_eq!(
            classify_line("out", "  - Locking symfony/deprecation-contracts (v3.5.1)"),
            OutputTag::Info
        );
    }

    #[test]
    fn composer_error_formats() {
        let failed = "Failed to download nunomaduro/collision from dist: The \"https://api.github.com/repos/nunomaduro/collision/zipball/abc\" file could not be written to D:\\dev\\my-app\\vendor\\nunomaduro\\collision\\x.zip: Failed to open stream: Permission denied";
        assert_eq!(classify_line("err", failed), OutputTag::Error);
        assert_eq!(
            classify_line("err", "In CurlDownloader.php line 1130:"),
            OutputTag::Error
        );
        assert_eq!(
            classify_line(
                "err",
                "  The \"https://repo.packagist.org/p2/laravel/framework.json\" file could not be downloaded (HTTP/2 567 )"
            ),
            OutputTag::Error
        );
        assert_eq!(classify_line("out", "[RuntimeException]"), OutputTag::Error);
        assert_eq!(
            classify_line("err", "[Composer\\Downloader\\TransportException]"),
            OutputTag::Error
        );
        assert_eq!(
            classify_line("err", "Error: something broke"),
            OutputTag::Error
        );
        assert_eq!(
            classify_line("err", "ERROR: something broke"),
            OutputTag::Error
        );
        assert_eq!(
            classify_line("out", "The directory \"D:\\dev\\my-app\" does not exist"),
            OutputTag::Error
        );
        assert_eq!(
            classify_line("out", "  Problem 1"),
            OutputTag::Info,
            "普通说明行不夸大"
        );
        // 带 ANSI 颜色的异常行
        assert_eq!(
            classify_line(
                "err",
                "\u{1b}[37;41mIn CurlDownloader.php line 1130:\u{1b}[39;49m"
            ),
            OutputTag::Error
        );
    }

    #[test]
    fn fatal_errors_are_fail() {
        assert_eq!(
            classify_line(
                "err",
                "PHP Fatal error:  Uncaught Error: Class \"Foo\" not found in D:\\app\\x.php:3"
            ),
            OutputTag::Fail
        );
        assert_eq!(
            classify_line(
                "err",
                "Fatal error: Allowed memory size of 134217728 bytes exhausted"
            ),
            OutputTag::Fail
        );
        assert_eq!(
            classify_line("err", "PHP Parse error:  syntax error, unexpected token \"}\" in D:\\app\\x.php on line 5"),
            OutputTag::Fail
        );
        assert_eq!(
            classify_line("err", "Uncaught Exception: boom"),
            OutputTag::Fail
        );
    }

    #[test]
    fn warnings_and_notices() {
        assert_eq!(
            classify_line("err", "Warning: The lock file is not up to date with the latest changes in composer.json."),
            OutputTag::Warn
        );
        assert_eq!(
            classify_line(
                "err",
                "PHP Warning:  Undefined array key \"foo\" in D:\\app\\x.php on line 3"
            ),
            OutputTag::Warn
        );
        assert_eq!(
            classify_line(
                "err",
                "Deprecated: Creation of dynamic property Foo::$bar is deprecated in D:\\app\\x.php on line 9"
            ),
            OutputTag::Warn
        );
        assert_eq!(
            classify_line("err", "PHP Deprecated:  Return type will not be compatible"),
            OutputTag::Warn
        );
        assert_eq!(
            classify_line("err", "警告：该配置项即将废弃"),
            OutputTag::Warn
        );
        // 显式警告前缀优先于错误关键字
        assert_eq!(
            classify_line("err", "Warning: The file \"D:\\a\" could not be written to"),
            OutputTag::Warn
        );
        assert_eq!(
            classify_line(
                "out",
                "Notice: Undefined index: foo in D:\\app\\x.php on line 2"
            ),
            OutputTag::Notice
        );
        assert_eq!(
            classify_line("out", "Note: 正在使用默认镜像源"),
            OutputTag::Notice
        );
        assert_eq!(
            classify_line("out", "提醒：可稍后在设置中更换镜像"),
            OutputTag::Notice
        );
    }

    #[test]
    fn success_config_and_info_defaults() {
        assert_eq!(
            classify_line("out", "Created project in E:\\dev\\my-app"),
            OutputTag::Success
        );
        assert_eq!(
            classify_line("out", "No security vulnerability advisories found"),
            OutputTag::Success
        );
        assert_eq!(
            classify_line("out", "Successfully installed 109 packages"),
            OutputTag::Success
        );
        assert_eq!(
            classify_line("out", "Generating optimized autoload files"),
            OutputTag::Config
        );
        assert_eq!(
            classify_line(
                "out",
                "Loading composer repositories with package information"
            ),
            OutputTag::Config
        );
        assert_eq!(classify_line("out", "Writing lock file"), OutputTag::Config);
        assert_eq!(classify_line("out", "正在写入配置…"), OutputTag::Config);

        // 普通 out 行 → Info
        assert_eq!(
            classify_line(
                "out",
                "Creating a \"laravel/laravel\" project at \"./my-app\""
            ),
            OutputTag::Info
        );
        assert_eq!(
            classify_line("out", "  - Locking foo/bar (v1.0.0)"),
            OutputTag::Info
        );
        assert_eq!(
            classify_line("out", "   INFO   Nothing to migrate."),
            OutputTag::Info
        );
        // 未匹配任何规则的 err 行 → Notice（不默认当错误）
        assert_eq!(
            classify_line("err", "Composer is operating slower than normal"),
            OutputTag::Notice
        );
        assert_eq!(classify_line("err", "   "), OutputTag::Info);
    }

    #[test]
    fn strip_ansi_keeps_text_and_utf8() {
        assert_eq!(
            strip_ansi("\u{1b}[32m  - Installing foo/bar\u{1b}[39m 依赖完成"),
            "  - Installing foo/bar 依赖完成"
        );
        assert_eq!(strip_ansi("普通文本"), "普通文本");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{07}abc"), "abc");
        assert_eq!(strip_ansi("tail\u{1b}"), "tail");
        assert_eq!(strip_ansi("a\u{1b}]0;unterminated"), "a");
    }

    #[test]
    fn log_line_serializes_snake_case_tags() {
        let cases = [
            (OutputTag::Info, "\"info\""),
            (OutputTag::Progress, "\"progress\""),
            (OutputTag::Download, "\"download\""),
            (OutputTag::Install, "\"install\""),
            (OutputTag::Config, "\"config\""),
            (OutputTag::Success, "\"success\""),
            (OutputTag::Notice, "\"notice\""),
            (OutputTag::Warn, "\"warn\""),
            (OutputTag::Error, "\"error\""),
            (OutputTag::Fail, "\"fail\""),
        ];
        for (tag, want) in cases {
            let line = ScaffoldLogLine {
                tag,
                text: "x".into(),
            };
            let json = serde_json::to_string(&line).unwrap();
            assert_eq!(json, format!("{{\"tag\":{want},\"text\":\"x\"}}"));
            let back: ScaffoldLogLine = serde_json::from_str(&json).unwrap();
            assert_eq!(back.tag, tag);
        }
    }
}
