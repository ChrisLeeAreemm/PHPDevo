// 事件监听 composable：组件挂载时注册，卸载时自动取消
import { onBeforeUnmount, onMounted } from 'vue';
import type { UnlistenFn } from '@tauri-apps/api/event';

export function useEvent(register: () => Promise<UnlistenFn>) {
  let unlisten: UnlistenFn | null = null;
  let disposed = false;
  onMounted(async () => {
    try {
      const fn = await register();
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    } catch {
      /* 非 Tauri 环境（纯浏览器预览）忽略 */
    }
  });
  onBeforeUnmount(() => {
    disposed = true;
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  });
}
