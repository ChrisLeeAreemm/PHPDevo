// 备份与恢复（B3）：任务状态、进度事件、备份历史与恢复预览。
// 进度事件由 App.vue 常驻监听写入本 store；切换页面后任务状态与结果保留。
import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import {
  errText,
  formatBytes,
  type BackupCreateReport,
  type BackupInspect,
  type BackupList,
  type BackupOptions,
  type BackupProgress,
  type RestoreReport,
} from '../types/models';
import { useAppStore } from './app';
import { useSitesStore } from './sites';
import { useServicesStore } from './services';

/** 一键备份勾选项的本地持久化 key 与默认值（默认全选）。 */
export const BACKUP_OPTIONS_KEY = 'phpdevo.backup.options';
const DEFAULT_BACKUP_OPTIONS: BackupOptions = {
  sites: true,
  config: true,
  databases: true,
  hosts: true,
};

/** 读取持久化的勾选状态：字段必须为严格布尔且至少一项为 true，否则回退全选。 */
function loadBackupOptions(): BackupOptions {
  try {
    const raw = window.localStorage.getItem(BACKUP_OPTIONS_KEY);
    if (!raw) return { ...DEFAULT_BACKUP_OPTIONS };
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object') return { ...DEFAULT_BACKUP_OPTIONS };
    const p = parsed as Record<string, unknown>;
    const next: BackupOptions = {
      sites: p.sites === true,
      config: p.config === true,
      databases: p.databases === true,
      hosts: p.hosts === true,
    };
    if (!next.sites && !next.config && !next.databases && !next.hosts) {
      return { ...DEFAULT_BACKUP_OPTIONS };
    }
    return next;
  } catch {
    return { ...DEFAULT_BACKUP_OPTIONS };
  }
}

export const useBackupStore = defineStore('backup', () => {
  const kind = ref<'backup' | 'restore' | null>(null);
  const progress = ref<BackupProgress | null>(null);
  const elapsed = ref(0);
  const list = ref<BackupList | null>(null);
  const loadingList = ref(false);
  const inspecting = ref(false);
  const deleting = ref(false);
  const inspect = ref<BackupInspect | null>(null);
  const lastBackup = ref<BackupCreateReport | null>(null);
  const lastRestore = ref<RestoreReport | null>(null);
  /** 一键备份勾选状态（首次进入默认全选，之后从 localStorage 恢复上一次选择）。 */
  const options = ref<BackupOptions>(loadBackupOptions());

  /** 保存勾选状态到 store 与 localStorage（至少一项才持久化有效状态，全不选时仍保存，读取时回退全选）。 */
  function saveOptions(next: BackupOptions) {
    const safe: BackupOptions = {
      sites: next.sites === true,
      config: next.config === true,
      databases: next.databases === true,
      hosts: next.hosts === true,
    };
    options.value = safe;
    try {
      window.localStorage.setItem(BACKUP_OPTIONS_KEY, JSON.stringify(safe));
    } catch {
      // localStorage 不可用（隐私模式/配额）时忽略，勾选状态仍保留在内存
    }
  }

  let elapsedTimer: number | null = null;
  function startElapsed() {
    stopElapsed();
    elapsed.value = 0;
    elapsedTimer = window.setInterval(() => {
      elapsed.value += 1;
    }, 1000);
  }
  function stopElapsed() {
    if (elapsedTimer != null) {
      window.clearInterval(elapsedTimer);
      elapsedTimer = null;
    }
  }

  const busy = computed(() => kind.value !== null);
  const percent = computed<number | null>(() => progress.value?.percent ?? null);
  const title = computed(() => (kind.value === 'restore' ? '正在恢复备份' : '正在备份环境'));
  const message = computed(
    () =>
      progress.value?.message ||
      (kind.value === 'restore' ? '正在准备恢复…' : '正在准备备份…'),
  );

  /** 后端 `backup://progress` 事件入口（App.vue 常驻监听）。 */
  function handleProgress(p: BackupProgress) {
    if (kind.value && p.task !== kind.value) return;
    progress.value = p;
  }

  async function loadList() {
    loadingList.value = true;
    try {
      list.value = await api.backupList();
    } catch (e) {
      useAppStore().toast('error', '读取备份列表失败', errText(e));
    } finally {
      loadingList.value = false;
    }
  }

  async function runBackup(options: BackupOptions): Promise<boolean> {
    if (busy.value) return false;
    const app = useAppStore();
    kind.value = 'backup';
    progress.value = null;
    lastBackup.value = null;
    startElapsed();
    try {
      const rep = await api.backupCreate(options);
      lastBackup.value = rep;
      const dbCount = rep.manifest.databases.length;
      app.toast(
        'success',
        '备份完成',
        `${rep.file_name} · ${formatBytes(rep.size)}${dbCount ? ` · ${dbCount} 个数据库` : ''}`,
      );
      await loadList();
      return true;
    } catch (e) {
      app.toast('error', '备份失败', errText(e));
      return false;
    } finally {
      stopElapsed();
      kind.value = null;
      progress.value = null;
    }
  }

  async function inspectPath(path: string): Promise<boolean> {
    if (busy.value || inspecting.value) return false;
    const app = useAppStore();
    inspecting.value = true;
    inspect.value = null;
    try {
      inspect.value = await api.backupInspect(path);
      return true;
    } catch (e) {
      app.toast('error', '无法读取备份', errText(e));
      return false;
    } finally {
      inspecting.value = false;
    }
  }

  function clearInspect() {
    inspect.value = null;
  }

  async function runRestore(path: string, restoreDatabases: boolean): Promise<boolean> {
    if (busy.value) return false;
    const app = useAppStore();
    const sites = useSitesStore();
    const services = useServicesStore();
    kind.value = 'restore';
    progress.value = null;
    lastRestore.value = null;
    startElapsed();
    try {
      const rep = await api.backupRestore(path, restoreDatabases);
      lastRestore.value = rep;
      inspect.value = null;
      const failedDb = rep.databases.filter((d) => d.status === 'failed').length;
      const restoredDb = rep.databases.filter((d) => d.status === 'restored').length;
      const msg = `${rep.sites_count} 个站点${restoredDb ? `、${restoredDb} 个数据库` : ''}${
        failedDb ? `，${failedDb} 个数据库失败` : ''
      }`;
      app.toast(failedDb || rep.warnings.length ? 'warn' : 'success', '恢复完成', msg);
      // 配置与站点已整体替换：刷新全局设置、站点、服务状态与备份列表
      await Promise.all([app.init(), sites.refresh(), services.refresh(), loadList()]);
      return true;
    } catch (e) {
      // 后端在停服后失败时会把「已尝试恢复此前运行的服务；…恢复安全备份：<路径>」附在错误消息里；
      // 这里兜底补充回滚提示，并刷新服务状态（停服/回滚重启会改变服务运行状态）。
      const msg = errText(e);
      const hint = msg.includes('恢复安全备份') || msg.includes('pre-restore')
        ? ''
        : '（如需回滚，可在「备份历史」中恢复恢复前自动生成的安全备份 pre-restore-*.zip）';
      app.toast('error', '恢复失败', `${msg}${hint}`);
      await Promise.all([services.refresh(), loadList()]);
      return false;
    } finally {
      stopElapsed();
      kind.value = null;
      progress.value = null;
    }
  }

  async function deleteBackup(path: string): Promise<boolean> {
    if (busy.value || deleting.value) return false;
    const app = useAppStore();
    deleting.value = true;
    try {
      await api.backupDelete(path);
      if (inspect.value?.path === path) inspect.value = null;
      app.toast('success', '已删除备份', path);
      await loadList();
      return true;
    } catch (e) {
      app.toast('error', '删除备份失败', errText(e));
      return false;
    } finally {
      deleting.value = false;
    }
  }

  return {
    kind,
    progress,
    elapsed,
    list,
    loadingList,
    inspecting,
    deleting,
    inspect,
    lastBackup,
    lastRestore,
    options,
    saveOptions,
    busy,
    percent,
    title,
    message,
    handleProgress,
    loadList,
    runBackup,
    inspectPath,
    clearInspect,
    runRestore,
    deleteBackup,
  };
});
