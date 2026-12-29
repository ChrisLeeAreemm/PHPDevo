import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import {
  errText,
  type Site,
  type SiteDeleteOptions,
  type SiteDeleteReport,
  type SiteInput,
  type SitePatch,
} from '../types/models';
import { useAppStore } from './app';

export const useSitesStore = defineStore('sites', {
  state: () => ({
    list: [] as Site[],
    loading: false,
  }),
  getters: {
    webSites(state): Site[] {
      return state.list.filter((s) => s.kind === 'php' || s.kind === 'static');
    },
    cliSites(state): Site[] {
      return state.list.filter((s) => s.kind === 'webman');
    },
  },
  actions: {
    async refresh() {
      this.loading = true;
      try {
        this.list = await api.siteList();
      } catch (e) {
        useAppStore().toast('error', '加载站点失败', errText(e));
      } finally {
        this.loading = false;
      }
    },
    async create(input: SiteInput): Promise<Site | null> {
      try {
        const s = await api.siteCreate(input);
        await this.refresh();
        await useAppStore().refreshHosts();
        useAppStore().toast('success', '站点已创建', `${s.name} → ${s.hosts[0] ?? s.id}`);
        return s;
      } catch (e) {
        useAppStore().toast('error', '创建站点失败', errText(e));
        return null;
      }
    },
    async update(id: string, patch: SitePatch): Promise<Site | null> {
      try {
        const s = await api.siteUpdate(id, patch);
        await this.refresh();
        await useAppStore().refreshHosts();
        useAppStore().toast('success', '站点已更新', s.name);
        return s;
      } catch (e) {
        useAppStore().toast('error', '更新站点失败', errText(e));
        return null;
      }
    },
    async remove(
      id: string,
      options: SiteDeleteOptions = {
        delete_config: true,
        delete_dir: false,
      },
    ): Promise<{ ok: boolean; report?: SiteDeleteReport; error?: string }> {
      const site = this.list.find((x) => x.id === id);
      const label = site?.kind === 'webman' ? '项目' : '站点';
      try {
        const report = await api.siteDeleteWithOptions(id, options);
        await this.refresh();
        await useAppStore().refreshHosts();
        const parts: string[] = [];
        if (report.config_deleted) parts.push(site?.kind === 'webman' ? '项目配置' : '站点配置');
        if (report.dir_deleted) parts.push('代码目录');
        const title = report.config_deleted ? `${label}已删除` : '清理完成';
        useAppStore().toast('success', title, parts.length ? `已删除：${parts.join('、')}` : '');
        return { ok: true, report };
      } catch (e) {
        const msg = errText(e);
        useAppStore().toast('error', '删除失败', msg);
        return { ok: false, error: msg };
      }
    },
    async setEnabled(id: string, enabled: boolean): Promise<Site | null> {
      const current = this.list.find((x) => x.id === id);
      const prev = current?.enabled;
      if (current) current.enabled = enabled;
      try {
        const s = await api.siteUpdate(id, { enabled });
        await this.refresh();
        await useAppStore().refreshHosts();
        useAppStore().toast('success', enabled ? '站点已启用' : '站点已停用', s.name);
        return s;
      } catch (e) {
        if (current && prev !== undefined) current.enabled = prev;
        useAppStore().toast('error', enabled ? '启用站点失败' : '停用站点失败', errText(e));
        return null;
      }
    },
    async setPhpVersion(id: string, version: string): Promise<Site | null> {
      try {
        const s = await api.phpSetSiteVersion(id, version);
        await this.refresh();
        useAppStore().toast('success', 'PHP 版本已切换', `${s.name} → PHP ${version}`);
        return s;
      } catch (e) {
        useAppStore().toast('error', '切换 PHP 版本失败', errText(e));
        return null;
      }
    },
    async openUrl(id: string) {
      try {
        await api.siteOpenUrl(id);
      } catch (e) {
        useAppStore().toast('error', '无法打开浏览器', errText(e));
      }
    },
  },
});
