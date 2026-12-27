// 统一的确认对话框：使用 tauri-plugin-dialog 的原生 ask，并 await 用户真实选择。
//
// 不能用 window.confirm：在 Tauri 的 WebView2 下它不会阻塞脚本（对话框弹出的同时
// 立即返回），导致「确认卸载/删除」的对话框还在屏幕上时，后续删除逻辑就已经执行、
// UI 先行变成未安装/已删除。这里改为原生对话框 + Promise，确认前不执行任何操作。
import { ask } from '@tauri-apps/plugin-dialog';

export interface ConfirmOptions {
  title?: string;
  okLabel?: string;
  cancelLabel?: string;
  kind?: 'info' | 'warning' | 'error';
}

/** 危险操作确认：返回 true 表示用户明确点击了确认；取消、关闭对话框或对话框失败均返回 false。 */
export async function confirmAction(message: string, opts: ConfirmOptions = {}): Promise<boolean> {
  try {
    return await ask(message, {
      title: opts.title ?? 'PHPDevo',
      kind: opts.kind ?? 'warning',
      okLabel: opts.okLabel ?? '确定',
      cancelLabel: opts.cancelLabel ?? '取消',
    });
  } catch (e) {
    console.error('[confirm] dialog failed:', e);
    return false;
  }
}
