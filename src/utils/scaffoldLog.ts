// B6 创建框架项目「构建输出」：语义标签的显示名、旧纯文本日志的回退分类与格式化。
// 权威分类在后端 `scaffold::log::classify_line`；这里的 `classifyPlainLogLine` 仅用于
// 旧报告 `report.log_tail`（纯字符串、无标签）在前端的回退分类，规则尽量与后端保持一致。
import type { ScaffoldLogLine, ScaffoldOutputTag } from '../types/models';

export const SCAFFOLD_LOG_TAG_LABELS: Record<ScaffoldOutputTag, string> = {
  info: 'INFO',
  progress: 'PROGRESS',
  download: 'DOWNLOAD',
  install: 'INSTALL',
  config: 'CONFIG',
  success: 'SUCCESS',
  notice: 'NOTICE',
  warn: 'WARN',
  error: 'ERROR',
  fail: 'FAIL',
};

/** 进度条（必须整行只有进度信息，Composer 在同一行追加的错误不能被误吞）：
 *  `85/100 [=========>-------]  85%`、`[==========] 100%` */
const RE_PROGRESS_COUNTED = /^\d+\s*\/\s*\d+\s*\[[^\]]*\]\s*\d*\s*%?$/;
const RE_PROGRESS_BAR = /^\[\s*[=#>\-. ]{6,}\s*\]\s*\d+\s*%$/;

/** 致命失败：Fatal error / Parse error / Uncaught / 段错误 */
const RE_FAIL = /fatal error|parse error|uncaught|segmentation fault/i;

/** 显式警告前缀（优先于「错误」规则） */
const RE_WARN_PREFIX = /^(warning:|php warning:|\[warning\]|warning |deprecated:|deprecated |php deprecated:|warn {2}|警告)/i;
const RE_WARN_ANY = /warning:|<warning>|deprecated:|警告/i;

/** 明确的错误行 */
const RE_ERROR = new RegExp(
  [
    'failed to ',
    'permission denied',
    'could not be (written|downloaded|saved|found|resolved|installed|updated)',
    'could not be ',
    'could not find package',
    'file could not be',
    'the checksum verification',
    'does not exist',
    'no such file or directory',
    'not writable',
  ].join('|'),
  'i',
);
const RE_IN_LINE = /^in\s+.+\s+line\s+\d+\s*:?\s*$/i;
const RE_ERROR_PREFIX = /^error([:!]| {2,}|$)/i;

const RE_NOTICE =
  /^(notice:|php notice:|note:|reminder:|提示[：:]|提醒[：:]|\[notice\])/i;

const RE_SUCCESS_PREFIX = /^(created project in |successfully|finished)/i;
const RE_SUCCESS_ANY = /no security vulnerability advisories found|成功/i;

const RE_DOWNLOAD = /^(-?\s*)?(downloading)(\s|$)/i;

const RE_INSTALL = /^(-?\s*)?(installing|upgrading|downgrading|removing|symlinking)\s/i;
const RE_INSTALL_ANY = /extracting archive|正在安装|正在卸载/i;

const RE_CONFIG_PREFIX = /^(generating\s|writing lock file|loading composer repositories)/i;
const RE_CONFIG_ANY = /正在写入配置|写入\s*\.env|写入配置/;

/**
 * 旧纯文本日志行（`report.log_tail` 或无 tag 的旧后端事件）的轻量回退分类。
 * 没有流信息，未匹配的行按「信息」处理（不会误标成错误）。
 */
export function classifyPlainLogLine(line: string): ScaffoldOutputTag {
  const t = line.trim();
  if (!t) return 'info';
  if (RE_PROGRESS_COUNTED.test(t) || RE_PROGRESS_BAR.test(t)) return 'progress';
  if (RE_FAIL.test(t)) return 'fail';
  if (RE_WARN_PREFIX.test(t)) return 'warn';
  if (
    RE_ERROR.test(t) ||
    RE_IN_LINE.test(t) ||
    RE_ERROR_PREFIX.test(t) ||
    (t.startsWith('[') && /exception\]/i.test(t))
  ) {
    return 'error';
  }
  if (RE_WARN_ANY.test(t)) return 'warn';
  if (RE_NOTICE.test(t)) return 'notice';
  if (RE_SUCCESS_PREFIX.test(t) || RE_SUCCESS_ANY.test(t)) return 'success';
  if (RE_DOWNLOAD.test(t) || t.includes('正在下载')) return 'download';
  if (RE_INSTALL.test(t) || RE_INSTALL_ANY.test(t)) return 'install';
  if (RE_CONFIG_PREFIX.test(t) || RE_CONFIG_ANY.test(t)) return 'config';
  return 'info';
}

/** 带标签前缀的一行日志文本（用于「复制日志」「复制错误信息」）。 */
export function formatLogLine(l: ScaffoldLogLine): string {
  const label = SCAFFOLD_LOG_TAG_LABELS[l.tag] ?? 'INFO';
  return `[${label}] ${l.text}`;
}

/** 把纯文本日志（按行）转成结构化日志行；末尾空行不保留（与旧的 split 语义一致）。 */
export function plainTextToLogLines(text: string): ScaffoldLogLine[] {
  if (!text) return [];
  const lines = text.split(/\r?\n/);
  if (lines.length && lines[lines.length - 1] === '') lines.pop();
  return lines.map((line) => ({ tag: classifyPlainLogLine(line), text: line }));
}
