import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import {
  errCode,
  errText,
  type AppInfo,
  type Notice,
  type PrereqReport,
  type RecoveryReport,
  type Settings,
  type SettingsPatch,
} from '../types/models';

export interface Toast {
  id: number;
  level: string;
  title: string;
  message: string;
}

let toastSeq = 1;

export const useAppStore = defineStore('app', {
  state: () => ({
    info: null as AppInfo | null,
    prereq: null as PrereqReport | null,
    recovery: null as RecoveryReport | null,
    settings: null as Settings | null,
    hostsPending: 0,
    hostsWritable: false,
    toasts: [] as Toast[],
    ready: false,
    globalBusy: false,
  }),
  actions: {
    toast(level: string, title: string, message = '') {
      const id = toastSeq++;
      this.toasts.push({ id, level, title, message });
      const ttl = level === 'error' ? 9000 : level === 'warn' ? 7000 : 4500;
      window.setTimeout(() => this.dismissToast(id), ttl);
    },
    dismissToast(id: number) {
      this.toasts = this.toasts.filter((t) => t.id !== id);
    },
    pushNotice(n: Notice) {
      this.toast(n.level, n.title, n.message);
    },
    async init() {
      try {
        this.info = await api.appGetInfo();
        this.settings = this.info.settings;
        this.prereq = await api.prereqCheck();
        this.recovery = await api.recoveryCheck();
        await this.refreshHosts();
        this.ready = true;
      } catch (e) {
        this.toast('error', '初始化失败', errText(e));
      }
    },
    async refreshHosts() {
      try {
        const h = await api.hostsStatus();
        this.hostsPending =
          h.pending_entries.length + (h.obsolete_entries?.length ?? 0);
        this.hostsWritable = h.writable;
      } catch {
        /* hosts 不可读时忽略 */
      }
    },
    async refreshPrereq() {
      try {
        this.prereq = await api.prereqCheck();
      } catch {
        /* ignore */
      }
    },
    async saveSettings(patch: SettingsPatch): Promise<boolean> {
      try {
        this.settings = await api.settingsUpdate(patch);
        if (this.info) this.info.settings = this.settings;
        this.toast('success', '设置已保存', '端口等变更在重启/重载对应服务后生效');
        return true;
      } catch (e) {
        this.toast('error', '保存设置失败', errText(e));
        return false;
      }
    },
    async startAll() {
      this.globalBusy = true;
      try {
        await api.servicesStartAll();
      } catch (e) {
        this.toast('error', '全局启动失败', errText(e));
      } finally {
        this.globalBusy = false;
      }
    },
    async stopAll() {
      this.globalBusy = true;
      try {
        await api.servicesStopAll();
      } catch (e) {
        this.toast('error', '全局停止失败', errText(e));
      } finally {
        this.globalBusy = false;
      }
    },
    async syncHosts(): Promise<boolean> {
      try {
        const r = await api.hostsSync();
        this.toast('success', 'hosts 已同步', `写入 ${r.written} 条，备份：${r.backup_path}`);
        await this.refreshHosts();
        return true;
      } catch (e) {
        if (errCode(e) === 'elevated.cancelled') {
          this.toast('warn', 'hosts 未更新', '可在「设置 → hosts」重试，或以管理员身份打开 hosts 文件手动编辑。');
        } else {
          this.toast('error', 'hosts 同步失败', errText(e));
        }
        await this.refreshHosts();
        return false;
      }
    },
    async installVcredist(): Promise<boolean> {
      try {
        const r = await api.vcredistInstall();
        this.toast(r.ok ? 'success' : 'warn', 'VC++ 运行库', r.message);
        await this.refreshPrereq();
        return r.ok;
      } catch (e) {
        this.toast('error', '安装 VC++ 运行库失败', errText(e));
        return false;
      }
    },
    clearRecovery() {
      this.recovery = null;
    },
    async refreshEngine() {
      try {
        const kind = await api.engineGet();
        if (this.settings) this.settings.engine = kind;
        if (this.info) this.info.settings.engine = kind;
      } catch {
        /* 忽略：下次 app.init 会重新读取 */
      }
    },
  },
});
