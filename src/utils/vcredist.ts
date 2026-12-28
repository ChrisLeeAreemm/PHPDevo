// VC++ 运行库安装流程的进度文案（下载 → 校验 → 安装），供提示条 / 全局任务胶囊 / 运行时表格共用
import { formatBytes, type DownloadProgress } from '../types/models';

export interface VcredistStage {
  /** 阶段短标题（如「下载安装包 45%」「正在静默安装…」） */
  label: string;
  /** 详细说明（字节数 / 提示） */
  detail: string;
  /** 0–100；null 表示不确定进度（显示循环动画） */
  percent: number | null;
}

export function vcredistStage(p?: DownloadProgress | null): VcredistStage {
  if (!p) {
    return { label: '正在准备…', detail: '连接下载源…', percent: null };
  }
  switch (p.phase) {
    case 'verify':
      return { label: '校验安装包…', detail: '正在校验 SHA-256…', percent: null };
    case 'download': {
      if (p.total && p.total > 0) {
        const percent = Math.min(100, Math.round((p.received / p.total) * 100));
        return {
          label: `下载安装包 ${percent}%`,
          detail: `${formatBytes(p.received)} / ${formatBytes(p.total)}`,
          percent,
        };
      }
      return {
        label: '下载安装包…',
        detail: p.received > 0 ? `已下载 ${formatBytes(p.received)}` : '正在连接下载源…',
        percent: null,
      };
    }
    case 'extract':
      return { label: '准备安装文件…', detail: '正在放置安装包…', percent: null };
    case 'install':
      return {
        label: '正在静默安装…',
        detail: '安装程序正在运行（/install /quiet /norestart），通常需要 10–60 秒，请稍候',
        percent: null,
      };
    default:
      return { label: p.phase, detail: '', percent: null };
  }
}
