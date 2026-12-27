import { defineStore } from 'pinia';
import { check, type Update } from '@tauri-apps/plugin-updater';
import { useAppStore } from './app';
import { errText } from '../types/models';

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  date?: string;
  body?: string;
}

// 当前待安装更新句柄（不放进 Pinia state，避免被响应式代理）
let pending: Update | null = null;

async function disposePending() {
  if (pending) {
    try {
      await pending.close();
    } catch {
      /* 已释放或不可关闭时忽略 */
    }
    pending = null;
  }
}

export const useUpdateStore = defineStore('update', {
  state: () => ({
    checking: false,
    installing: false,
    info: null as UpdateInfo | null,
    checkedAt: '',
    error: '',
    progress: {
      downloaded: 0,
      total: 0,
      phase: '' as '' | 'downloading' | 'installing' | 'done',
    },
  }),
  actions: {
    /** 检查更新；silent=true 用于启动时静默检查（不弹提示、不记录网络错误） */
    async checkUpdate(silent = false) {
      if (this.checking || this.installing) return;
      const app = useAppStore();
      this.checking = true;
      if (!silent) this.error = '';
      try {
        await disposePending();
        const update = await check();
        if (update) {
          pending = update;
          this.info = {
            version: update.version,
            currentVersion: update.currentVersion,
            date: update.date,
            body: update.body,
          };
          if (!silent) {
            app.toast('info', `发现新版本 v${update.version}`, '可在「设置 → 软件更新」中下载安装');
          }
        } else {
          this.info = null;
          if (!silent) app.toast('success', '当前已是最新版本', '没有可用的更新');
        }
        this.checkedAt = new Date().toLocaleString();
      } catch (e) {
        if (!silent) {
          this.error = errText(e);
          app.toast('error', '检查更新失败', this.error);
        }
      } finally {
        this.checking = false;
      }
    },

    /** 下载并安装更新（Windows 安装完成后自动重启程序） */
    async installUpdate() {
      if (!pending || this.installing) return;
      const app = useAppStore();
      this.installing = true;
      this.error = '';
      this.progress = { downloaded: 0, total: 0, phase: 'downloading' };
      try {
        const target = pending;
        await target.downloadAndInstall(
          (ev) => {
            if (ev.event === 'Started') {
              this.progress.total = ev.data.contentLength ?? 0;
              this.progress.phase = 'downloading';
            } else if (ev.event === 'Progress') {
              this.progress.downloaded += ev.data.chunkLength;
            } else if (ev.event === 'Finished') {
              this.progress.phase = 'installing';
            }
          },
          { restartAfterInstall: true },
        );
        this.progress.phase = 'done';
      } catch (e) {
        this.error = errText(e);
        app.toast('error', '安装更新失败', this.error);
        this.installing = false;
        this.progress.phase = '';
      }
    },
  },
});
