// Composer 运行状态：站点项目 / 任意目录两种模式、目标环境探测、执行与实时输出（跨页面保留）。
import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import { onComposerOutput } from '../api/events';
import {
  errText,
  type ComposerOutput,
  type ComposerTargetInfo,
  type ScaffoldLogLine,
} from '../types/models';
import { useAppStore } from './app';

export type ComposerMode = 'project' | 'dir';

/** 目录模式下后端 composer://output 事件固定使用的 site_id */
export const COMPOSER_DIR_RUN_KEY = '__current_dir__';

const KEY_MODE = 'phpdevo.composer.mode';
const KEY_SITE = 'phpdevo.composer.site';
const KEY_DIR = 'phpdevo.composer.dir';

/** 输出行上限（超出裁掉最旧） */
const MAX_LINES = 500;

// 模块级：事件监听只注册一次；探测序号用于丢弃过期的目标检测结果
let composerListenerRegistered = false;
let infoSeq = 0;

function readStorage(key: string): string {
  try {
    return window.localStorage.getItem(key) ?? '';
  } catch {
    return '';
  }
}

function writeStorage(key: string, value: string): void {
  try {
    if (value) window.localStorage.setItem(key, value);
    else window.localStorage.removeItem(key);
  } catch {
    /* 非 Tauri / 存储被禁用时忽略 */
  }
}

export const useComposerStore = defineStore('composer', {
  state: () => ({
    initialized: false,
    mode: 'project' as ComposerMode,
    siteId: '',
    dirPath: '',
    // 各模式独立命令草稿（不持久化）
    commands: { project: 'install', dir: 'install' } as Record<ComposerMode, string>,
    target: null as ComposerTargetInfo | null,
    targetLoading: false,
    targetError: '',
    targetResolvedKey: '',
    running: false,
    activeRunKey: '',
    lines: [] as ScaffoldLogLine[],
    resultCode: null as number | null,
    resultTail: '',
    lastRunDir: '',
    lastRunAutoLocated: false,
    lastDurationMs: null as number | null,
  }),
  getters: {
    command: (state) => state.commands[state.mode],
    targetKey: (state) =>
      state.mode === 'project' ? `project:${state.siteId}` : `dir:${state.dirPath.trim()}`,
    canRun(state): boolean {
      if (state.running) return false;
      if (state.mode === 'project') {
        if (!state.siteId) return false;
      } else if (!state.dirPath.trim()) {
        return false;
      }
      const key = state.mode === 'project' ? `project:${state.siteId}` : `dir:${state.dirPath.trim()}`;
      if (state.target && state.targetResolvedKey === key && !state.target.dir_exists) return false;
      return true;
    },
  },
  actions: {
    /** 首次进入：恢复持久化偏好；仅注册一次输出监听（非 Tauri 环境失败可重试）。 */
    async init(): Promise<void> {
      if (!this.initialized) {
        this.mode = readStorage(KEY_MODE) === 'dir' ? 'dir' : 'project';
        this.siteId = readStorage(KEY_SITE);
        this.dirPath = readStorage(KEY_DIR);
        this.initialized = true;
      }
      if (!composerListenerRegistered) {
        try {
          await onComposerOutput((o) => {
            this.handleOutput(o);
          });
          composerListenerRegistered = true;
        } catch {
          /* 非 Tauri 环境忽略，下次 init 再试 */
        }
      }
    },

    /** 仅接收当前运行对应目标的输出行（语义标签由后端统一分类，不再按 stderr 一律标错）。 */
    handleOutput(o: ComposerOutput) {
      if (!this.running || o.site_id !== this.activeRunKey) return;
      this.lines.push({ tag: o.tag || 'info', text: o.line });
      if (this.lines.length > MAX_LINES) {
        this.lines.splice(0, this.lines.length - MAX_LINES);
      }
    },

    setMode(mode: ComposerMode) {
      if (this.running || this.mode === mode) return;
      this.mode = mode;
      writeStorage(KEY_MODE, mode);
      this.target = null;
      this.targetError = '';
      this.targetResolvedKey = '';
      this.targetLoading = false;
      void this.refreshTargetInfo();
    },

    /** 记录站点选择；目录模式下仅保留 siteId（供切回项目模式），不打扰当前目录目标。 */
    selectSite(id: string) {
      if (this.running) return;
      this.siteId = id;
      writeStorage(KEY_SITE, id);
      if (this.mode !== 'project') return;
      this.target = null;
      this.targetError = '';
      this.targetResolvedKey = '';
      void this.refreshTargetInfo();
    },

    /** 仅更新目录输入；目标探测由页面防抖后调用 refreshTargetInfo。 */
    setDirPath(path: string) {
      if (this.running) return;
      const changed = path !== this.dirPath;
      this.dirPath = path;
      writeStorage(KEY_DIR, path);
      if (changed) {
        this.target = null;
        this.targetError = '';
        this.targetResolvedKey = '';
        infoSeq++;
        this.targetLoading = false;
      }
    },

    setCommand(text: string) {
      this.commands[this.mode] = text;
    },

    usePreset(args: string) {
      this.commands[this.mode] = args;
    },

    /** 探测当前目标的目录 / PHP / Composer 信息（竞态时丢弃过期结果；运行中调用无副作用）。 */
    async refreshTargetInfo(): Promise<void> {
      if (this.running) return;
      const mode = this.mode;
      const key = this.targetKey;
      const seq = ++infoSeq;
      const dir = this.dirPath.trim();
      if ((mode === 'project' && !this.siteId) || (mode === 'dir' && !dir)) {
        this.target = null;
        this.targetError = '';
        this.targetResolvedKey = '';
        this.targetLoading = false;
        return;
      }
      this.targetLoading = true;
      this.targetError = '';
      try {
        const info = await api.composerTargetInfo(
          mode === 'project' ? this.siteId : null,
          mode === 'dir' ? dir : null,
        );
        if (seq !== infoSeq || this.mode !== mode || this.targetKey !== key) return;
        this.target = info;
        this.targetResolvedKey = key;
        this.targetError = '';
      } catch (e) {
        if (seq !== infoSeq || this.mode !== mode || this.targetKey !== key) return;
        this.target = null;
        this.targetResolvedKey = '';
        this.targetError = errText(e);
      } finally {
        if (seq === infoSeq) this.targetLoading = false;
      }
    },

    /** 执行 Composer 命令：项目模式走 composer_run，目录模式走 composer_run_in_dir。 */
    async run(): Promise<void> {
      const app = useAppStore();
      if (this.running) return;
      const mode = this.mode;
      if (mode === 'project' && !this.siteId) {
        app.toast('warn', '请先选择要运行 Composer 的站点或 CLI 项目');
        return;
      }
      if (mode === 'dir' && !this.dirPath.trim()) {
        app.toast('warn', '请输入或选择要执行 Composer 的工作目录');
        return;
      }
      const raw = this.commands[mode].trim();
      const args = raw ? raw.split(/\s+/) : [];
      this.running = true;
      this.activeRunKey = mode === 'project' ? this.siteId : COMPOSER_DIR_RUN_KEY;
      this.lines = [];
      this.resultCode = null;
      this.resultTail = '';
      this.lastRunDir = '';
      this.lastRunAutoLocated = false;
      this.lastDurationMs = null;
      const startedAt = performance.now();
      try {
        const res =
          mode === 'project'
            ? await api.composerRun(this.siteId, args)
            : await api.composerRunInDir(this.dirPath.trim(), args);
        this.resultCode = res.code;
        this.resultTail = res.output_tail;
        this.lastRunDir = res.work_dir;
        this.lastRunAutoLocated = res.auto_located;
        this.lastDurationMs = Math.round(performance.now() - startedAt);
        const suffix = res.auto_located && res.work_dir ? ` · 已自动定位到 ${res.work_dir}` : '';
        app.toast(
          res.code === 0 ? 'success' : 'error',
          'Composer 执行完成',
          `退出码 ${res.code}${suffix}`,
        );
      } catch (e) {
        app.toast('error', 'Composer 执行失败', errText(e));
      } finally {
        this.running = false;
        this.activeRunKey = '';
      }
    },

    /** 清空上次运行的输出与结果（运行中不允许清空）。 */
    clearOutput() {
      if (this.running) return;
      this.lines = [];
      this.resultTail = '';
      this.resultCode = null;
      this.lastRunDir = '';
      this.lastRunAutoLocated = false;
      this.lastDurationMs = null;
    },
  },
});
