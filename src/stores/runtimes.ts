import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import {
  errCode,
  errText,
  RUNTIME_LABELS,
  type AppErrorPayload,
  type DownloadProgress,
  type InstallReport,
  type PhpExtension,
  type RuntimeStatus,
} from '../types/models';
import { useAppStore } from './app';

/** 扩展安装任务（常用扩展 / PECL）：存放在全局 store，切换页面后进度不丢失、不可重复触发 */
export interface ExtInstallTask {
  /** `${version}:${name}` */
  key: string;
  version: string;
  name: string;
  source: 'ext' | 'pecl';
  title: string;
  startedAt: number;
}

/** VC++ 运行库「下载并安装」任务（一次点击自动完成下载→静默安装） */
export interface VcredistSetupTask {
  startedAt: number;
  /** 已用时（秒），由 store 内定时器递增，驱动进度动画计时 */
  elapsed: number;
}

let vcredistTimer: number | null = null;

export const useRuntimesStore = defineStore('runtimes', {
  state: () => ({
    list: [] as RuntimeStatus[],
    progress: {} as Record<string, DownloadProgress>,
    loading: false,
    busy: {} as Record<string, boolean>,
    /** 扩展安装任务（key = `${version}:${name}`），全局同一时间仅一个 */
    extTasks: {} as Record<string, ExtInstallTask>,
    /** 扩展列表/任务变更序号：完成或失败后通知页面刷新扩展目录 */
    extRev: 0,
    /** 正在卸载的运行时（key = 行 `${id}:${version}` → 显示名称） */
    uninstalling: {} as Record<string, string>,
    /** 正在本地导入的运行时（key = 运行时 id → 显示名称） */
    importing: {} as Record<string, string>,
    /** VC++ 运行库下载并安装任务（进行中时非空） */
    vcredistSetup: null as VcredistSetupTask | null,
    /** 卸载 / 本地导入完成序号：通知页面刷新 PHP 版本列表等派生数据 */
    opRev: 0,
  }),
  actions: {
    async refresh() {
      this.loading = true;
      try {
        this.list = await api.runtimeList();
      } catch (e) {
        useAppStore().toast('error', '加载运行时列表失败', errText(e));
      } finally {
        this.loading = false;
      }
    },
    async install(id: string, version: string | null = null) {
      try {
        await api.runtimeInstall(id, version);
        await this.refresh();
      } catch (e) {
        useAppStore().toast('error', '启动安装失败', errText(e));
      }
    },
    /** 卸载运行时；`rowKey` 用于页面行按钮的「卸载中…」状态（与行 key 一致） */
    async uninstall(
      id: string,
      version: string | null = null,
      rowKey: string | null = null,
    ): Promise<boolean> {
      const key = rowKey ?? `${id}:${version ?? ''}`;
      if (this.uninstalling[key]) return false;
      const label = `${RUNTIME_LABELS[id] ?? id}${version ? ' ' + version : ''}`;
      this.uninstalling[key] = label;
      try {
        await api.runtimeUninstall(id, version);
        await this.refresh();
        useAppStore().toast('success', '运行时已卸载', label);
        return true;
      } catch (e) {
        useAppStore().toast('error', '卸载失败', errText(e));
        return false;
      } finally {
        delete this.uninstalling[key];
        this.opRev += 1;
      }
    },
    async importLocal(
      id: string,
      archivePath: string,
      version: string | null = null,
    ): Promise<InstallReport | null> {
      if (this.importing[id]) {
        useAppStore().toast('warn', '正在导入', '该运行时正在导入中，请稍候');
        return null;
      }
      const label = `${RUNTIME_LABELS[id] ?? id}${version ? ' ' + version : ''}`;
      this.importing[id] = label;
      try {
        const rep = await api.runtimeImportLocal(id, archivePath, version);
        await this.refresh();
        useAppStore().toast(
          'success',
          '本地导入成功',
          `${RUNTIME_LABELS[rep.id] ?? rep.id} ${rep.version}`,
        );
        return rep;
      } catch (e) {
        useAppStore().toast('error', '本地导入失败', errText(e));
        return null;
      } finally {
        delete this.importing[id];
        this.opRev += 1;
      }
    },
    async composerInstall() {
      try {
        await api.composerInstall();
        await this.refresh();
      } catch (e) {
        useAppStore().toast('error', '启动 Composer 安装失败', errText(e));
      }
    },

    /** 下载（若尚未下载）并静默安装 VC++ 运行库：后台单一命令完成，全程展示进度动画 */
    async setupVcredist(): Promise<boolean> {
      if (this.vcredistSetup) return false;
      const app = useAppStore();
      this.vcredistSetup = { startedAt: Date.now(), elapsed: 0 };
      if (vcredistTimer != null) window.clearInterval(vcredistTimer);
      vcredistTimer = window.setInterval(() => {
        if (this.vcredistSetup) this.vcredistSetup.elapsed += 1;
      }, 1000);
      try {
        const r = await api.vcredistSetup();
        app.toast(r.ok ? 'success' : 'warn', 'VC++ 运行库', r.message);
        return r.ok;
      } catch (e) {
        if (errCode(e) === 'elevated.cancelled') {
          app.toast('warn', '已取消安装', '未获得管理员授权，VC++ 运行库未安装');
        } else {
          app.toast('error', '安装 VC++ 运行库失败', errText(e));
        }
        return false;
      } finally {
        if (vcredistTimer != null) {
          window.clearInterval(vcredistTimer);
          vcredistTimer = null;
        }
        delete this.progress['vcredist'];
        this.vcredistSetup = null;
        await this.refresh();
        await app.refreshPrereq();
      }
    },

    // ---------------------------------------------------------------- PHP 扩展安装

    /** 常用扩展下载安装（状态与进度在 store：切换页面不丢失、不可重复触发） */
    async installExtension(version: string, item: PhpExtension): Promise<boolean> {
      if (Object.keys(this.extTasks).length) return false;
      const key = `${version}:${item.name}`;
      this.extTasks[key] = {
        key,
        version,
        name: item.name,
        source: 'ext',
        title: item.title,
        startedAt: Date.now(),
      };
      try {
        await api.phpExtensionInstall(version, item.name);
        useAppStore().toast(
          'success',
          `已安装并启用 ${item.title}`,
          item.version ? `版本 ${item.version}` : '',
        );
        return true;
      } catch (e) {
        useAppStore().toast('error', `安装 ${item.title} 失败`, errText(e));
        return false;
      } finally {
        delete this.progress[`ext:${version}:${item.name}`];
        delete this.extTasks[key];
        this.extRev += 1;
      }
    },

    /** 从 PECL 下载安装扩展 */
    async installPecl(
      version: string,
      name: string,
      packageVersion: string | null = null,
    ): Promise<{ ok: boolean; note: string | null }> {
      if (Object.keys(this.extTasks).length) return { ok: false, note: null };
      const key = `${version}:${name}`;
      this.extTasks[key] = {
        key,
        version,
        name,
        source: 'pecl',
        title: name,
        startedAt: Date.now(),
      };
      try {
        const diff = await api.phpExtensionPeclInstall(version, name, packageVersion);
        useAppStore().toast(
          'success',
          diff.note ?? `已从 PECL 安装并启用 ${name}`,
          '已写入 php.ini 并生效',
        );
        return { ok: true, note: diff.note ?? null };
      } catch (e) {
        useAppStore().toast('error', `从 PECL 安装 ${name} 失败`, errText(e));
        return { ok: false, note: null };
      } finally {
        delete this.progress[`ext:${version}:${name}`];
        delete this.extTasks[key];
        this.extRev += 1;
      }
    },

    handleProgress(p: DownloadProgress) {
      // 后台自动组件（如 php-cgi-spawner）不显示在界面进度中
      if (p.id === 'php-cgi-spawner') return;
      this.progress[p.id] = p;
    },
    handleInstalled(r: InstallReport) {
      if (r.id === 'php-cgi-spawner') {
        delete this.progress[r.id];
        return;
      }
      const app = useAppStore();
      app.toast('success', '运行时安装完成', `${RUNTIME_LABELS[r.id] ?? r.id} ${r.version}`);
      delete this.progress[r.id];
      this.refresh();
      if (r.id === 'vcredist') app.refreshPrereq();
    },
    handleError(e: AppErrorPayload & { id?: string }) {
      const app = useAppStore();
      if (e.id) delete this.progress[e.id];
      if (e.code === 'install.cancelled') {
        app.toast('warn', '已取消安装', '下载已中止，未安装任何文件');
      } else {
        app.toast('error', '运行时安装失败', e.message + (e.detail ? `（${e.detail}）` : ''));
      }
      this.refresh();
    },
  },
});
