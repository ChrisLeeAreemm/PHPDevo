import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import { errText, procKey, type EngineKind, type ProcId, type ServiceStatus } from '../types/models';
import { useAppStore } from './app';

export const useServicesStore = defineStore('services', {
  state: () => ({
    list: [] as ServiceStatus[],
    loading: false,
    busy: {} as Record<string, boolean>,
    reloadingEngine: false,
  }),
  getters: {
    byKey(state): Record<string, ServiceStatus> {
      const m: Record<string, ServiceStatus> = {};
      for (const s of state.list) m[procKey(s.id)] = s;
      return m;
    },
  },
  actions: {
    async refresh() {
      try {
        this.list = await api.serviceList();
      } catch (e) {
        useAppStore().toast('error', '加载服务列表失败', errText(e));
      }
    },
    handleEvent(s: ServiceStatus) {
      const k = procKey(s.id);
      const idx = this.list.findIndex((x) => procKey(x.id) === k);
      if (idx >= 0) {
        if (s.state === 'exited' || s.state === 'stopped') {
          this.list[idx] = {
            ...this.list[idx],
            state: s.state,
            pid: null,
            exit_code: s.exit_code ?? null,
            started_at: null,
          };
        } else {
          this.list[idx] = { ...this.list[idx], ...s };
        }
      } else if (s.state === 'running' || s.state === 'stopping') {
        this.list.push(s);
      }
    },
    async start(id: ProcId): Promise<boolean> {
      const k = procKey(id);
      this.busy[k] = true;
      try {
        const s = await api.serviceStart(id);
        this.handleEvent(s);
        return true;
      } catch (e) {
        useAppStore().toast('error', '启动失败', errText(e));
        await this.refresh();
        return false;
      } finally {
        this.busy[k] = false;
      }
    },
    async stop(id: ProcId): Promise<boolean> {
      const k = procKey(id);
      this.busy[k] = true;
      try {
        const s = await api.serviceStop(id);
        this.handleEvent(s);
        return true;
      } catch (e) {
        useAppStore().toast('error', '停止失败', errText(e));
        return false;
      } finally {
        this.busy[k] = false;
      }
    },
    async restart(id: ProcId): Promise<boolean> {
      const k = procKey(id);
      this.busy[k] = true;
      try {
        const s = await api.serviceRestart(id);
        this.handleEvent(s);
        return true;
      } catch (e) {
        useAppStore().toast('error', '重启失败', errText(e));
        await this.refresh();
        return false;
      } finally {
        this.busy[k] = false;
      }
    },
    async reloadEngine() {
      if (this.reloadingEngine) return null;
      this.reloadingEngine = true;
      try {
        const r = await api.engineReload();
        if (r.ok) {
          useAppStore().toast('success', '引擎重载成功', r.output);
        } else {
          useAppStore().toast('error', r.checked ? '引擎重载失败' : '配置校验未通过', r.output);
        }
        return r;
      } catch (e) {
        useAppStore().toast('error', '重载失败', errText(e));
        return null;
      } finally {
        this.reloadingEngine = false;
      }
    },
    async setEngine(kind: EngineKind): Promise<boolean> {
      const app = useAppStore();
      try {
        const next = await api.engineSet(kind);
        app.toast('success', `已切换到 ${next === 'nginx' ? 'Nginx' : 'Apache'}`);
        if (app.settings) app.settings.engine = next;
        await this.refresh();
        return true;
      } catch (e) {
        app.toast('error', '切换引擎失败', errText(e));
        // 切换失败时以后端实际引擎为准，避免界面按钮停留在错误状态
        await Promise.all([app.refreshEngine(), this.refresh()]);
        return false;
      }
    },
  },
});
