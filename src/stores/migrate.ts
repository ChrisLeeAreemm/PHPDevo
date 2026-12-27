// 迁移任务与扫描选择状态：事件监听由 App.vue 常驻写入本 store。
// 迁移进行中或切换路由后，扫描结果、勾选项、进度、用时与结果报告均保留，不会重置为全选。
import { computed, reactive, ref } from 'vue';
import { defineStore } from 'pinia';
import { api } from '../api/ipc';
import {
  errText,
  type DbImportItem,
  type DetectedEnv,
  type MigrateDbProgress,
  type MigrateSiteInput,
  type MigrateSitesReport,
} from '../types/models';
import { useAppStore } from './app';
import { useSitesStore } from './sites';
import { useServicesStore } from './services';

export interface MigrateDbJob {
  client_exe: string;
  dump_exe: string;
  source_port: number;
  user: string;
  password: string;
  databases: string[];
}

export type MigrateMode = 'sites' | 'dbs';

function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v >= 100 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

/** 单库各阶段在总进度中的占比（preparing 阶段由后端单独标记 index=0） */
function stageFraction(stage: string): number {
  switch (stage) {
    case 'transferring':
    case 'exporting':
    case 'importing':
      return 0.6;
    case 'imported':
    case 'skipped':
    case 'failed':
      return 1;
    default:
      return 0.05;
  }
}

export const useMigrateStore = defineStore('migrate', () => {
  // ---------- 扫描与勾选状态（切换页面后保留）----------
  const scanned = ref(false);
  const scanning = ref(false);
  const envs = ref<DetectedEnv[]>([]);
  const extraRoots = ref<string[]>([]);
  const activeEnv = ref(0);
  const selectedSites = reactive<Record<string, boolean>>({});
  const selectedDbs = reactive<Record<string, boolean>>({});
  const dbPassword = reactive<Record<string, string>>({});
  const dbUser = reactive<Record<string, string>>({});
  const dbConnecting = reactive<Record<string, boolean>>({});
  const dbProbeError = reactive<Record<string, string>>({});
  const targetEngine = ref<'mysql' | 'mariadb'>('mysql');
  const overwrite = ref(false);

  /** 应用扫描结果并按默认规则初始化勾选（仅用户主动扫描/重扫时调用）。 */
  function applyScan(list: DetectedEnv[]) {
    envs.value = list;
    scanned.value = true;
    if (activeEnv.value >= list.length) activeEnv.value = 0;
    for (const k of Object.keys(selectedSites)) delete selectedSites[k];
    for (const k of Object.keys(selectedDbs)) delete selectedDbs[k];
    for (const k of Object.keys(dbProbeError)) delete dbProbeError[k];
    list.forEach((env, e) => {
      env.sites.forEach((s, i) => {
        if (s.exists && !s.conflict) selectedSites[`${e}:${i}`] = true;
      });
      env.db_servers.forEach((db, d) => {
        if (db.reachable) {
          db.databases.forEach((n) => {
            selectedDbs[`${e}:${d}:${n}`] = true;
          });
        }
        if (db.used_password != null) dbPassword[`${e}:${d}`] = db.used_password;
      });
    });
  }

  // ---------- 任务状态 ----------
  const mode = ref<MigrateMode | null>(null);
  const canceling = ref(false);
  const progressText = ref('');
  const dbProg = ref<MigrateDbProgress | null>(null);
  const elapsed = ref(0);

  const siteReport = ref<MigrateSitesReport | null>(null);
  const siteError = ref('');
  const dbReport = ref<DbImportItem[] | null>(null);
  const dbNotes = ref<string[]>([]);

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

  const importing = computed(() => mode.value !== null);

  const dbPercent = computed(() => {
    const p = dbProg.value;
    if (!p) return 0;
    if (p.stage === 'preparing' || !p.total) return 4;
    const done = Math.max(p.index - 1, 0);
    return Math.max(4, Math.min(100, Math.round(((done + stageFraction(p.stage)) / p.total) * 100)));
  });

  const progressTitle = computed(() => {
    if (mode.value === 'sites') return '正在迁移站点';
    const p = dbProg.value;
    if (!p) return '正在迁移…';
    if (p.stage === 'preparing') return '正在准备目标数据库';
    return `正在迁移数据库（${Math.min(Math.max(p.index, 1), p.total)} / ${p.total}）`;
  });

  /** 流式迁移的实时字节数与速率（如 “1.2 GB · 45.6 MB/s”） */
  const transferInfo = computed(() => {
    const p = dbProg.value;
    if (!p || p.stage !== 'transferring' || !p.bytes_done) return '';
    const parts = [`已迁移 ${formatBytes(p.bytes_done)}`];
    if (p.rate_bps > 0) parts.push(`${formatBytes(p.rate_bps)}/s`);
    return parts.join(' · ');
  });

  const progressMessage = computed(() => {
    if (mode.value === 'sites') return progressText.value || '正在创建站点并同步域名…';
    const base = dbProg.value?.message || progressText.value || '准备中…';
    if (canceling.value) return '正在取消迁移…';
    const t = transferInfo.value;
    return t ? `${base} · ${t}` : base;
  });

  const migSteps = computed(() => {
    const p = dbProg.value;
    if (!p) return [];
    const rank: Record<string, number> = {
      preparing: 0,
      transferring: 1,
      exporting: 1,
      importing: 1,
      imported: 2,
      skipped: 2,
      failed: 2,
    };
    const cur = rank[p.stage] ?? 0;
    const failed = p.stage === 'failed';
    const skipped = p.stage === 'skipped';
    return [
      { key: 'preparing', label: '准备', r: 0 },
      { key: 'transferring', label: '迁移数据', r: 1 },
      { key: 'done', label: failed ? '失败' : skipped ? '跳过' : '完成', r: 2 },
    ].map((st) => ({
      key: st.key,
      label: st.label,
      active: (st.r === 2 && cur === 2) || (st.r < 2 && st.r === cur),
      done: cur > st.r && st.r < 2,
      failed: failed && st.r === 2,
    }));
  });

  /** 后端 `migrate://db-progress` 事件入口（App.vue 常驻监听） */
  function handleDbProgress(p: MigrateDbProgress) {
    if (mode.value !== 'dbs') return;
    dbProg.value = p;
  }

  /** 取消正在进行的数据库迁移：当前库中止并清理，其余库标记为跳过 */
  async function cancel() {
    if (mode.value !== 'dbs' || canceling.value) return;
    canceling.value = true;
    try {
      await api.migrateCancel();
    } catch {
      canceling.value = false;
    }
  }

  /** 独立迁移站点（仅创建站点配置并同步 hosts，不移动代码目录）。 */
  async function runSites(siteInputs: MigrateSiteInput[]) {
    if (importing.value || siteInputs.length === 0) return;
    const app = useAppStore();
    const sitesStore = useSitesStore();
    const services = useServicesStore();
    mode.value = 'sites';
    siteError.value = '';
    siteReport.value = null;
    progressText.value = `正在迁移 ${siteInputs.length} 个站点…`;
    startElapsed();
    try {
      const rep = await api.migrateImportSites(siteInputs);
      siteReport.value = rep;
      if (rep.created.length) {
        await sitesStore.refresh();
        await services.refresh();
      }
      await app.refreshHosts();
      app.toast(
        rep.created.length > 0 ? 'success' : 'warn',
        '站点迁移完成',
        `成功导入 ${rep.created.length} 个，跳过 ${rep.skipped.length} 个`,
      );
    } catch (err) {
      siteError.value = errText(err);
      app.toast('error', '站点迁移失败', errText(err));
    } finally {
      stopElapsed();
      mode.value = null;
      progressText.value = '';
    }
  }

  /** 独立迁移数据库。 */
  async function runDbs(dbJobs: MigrateDbJob[], target: 'mysql' | 'mariadb', ow: boolean) {
    if (importing.value || dbJobs.length === 0) return;
    const app = useAppStore();
    mode.value = 'dbs';
    canceling.value = false;
    dbProg.value = null;
    dbReport.value = [];
    dbNotes.value = [];
    progressText.value = `正在迁移 ${dbJobs.length} 组数据库…`;
    startElapsed();
    const items: DbImportItem[] = [];
    const notes: string[] = [];
    try {
      for (const job of dbJobs) {
        progressText.value = `正在迁移数据库（${job.databases.length} 个）…`;
        try {
          const rep = await api.migrateImportDatabases({
            client_exe: job.client_exe,
            dump_exe: job.dump_exe,
            port: job.source_port,
            user: job.user || 'root',
            password: job.password,
            databases: job.databases,
            target,
            overwrite: ow,
          });
          items.push(...rep.results);
          if (rep.note && !notes.includes(rep.note)) notes.push(rep.note);
        } catch (err) {
          for (const n of job.databases) {
            items.push({ name: n, status: 'failed', message: errText(err) });
          }
        }
        dbReport.value = [...items];
        dbNotes.value = [...notes];
      }
      await app.refreshHosts();
      const okDbs = items.filter((x) => x.status === 'imported').length;
      const cancelled = items.some((x) => x.message === '已取消迁移');
      app.toast(
        okDbs > 0 ? 'success' : 'warn',
        cancelled ? '数据库迁移已取消' : '数据库迁移完成',
        `成功导入 ${okDbs} 个数据库${cancelled ? '，其余已取消' : ''}`,
      );
    } finally {
      stopElapsed();
      mode.value = null;
      canceling.value = false;
      progressText.value = '';
      dbProg.value = null;
    }
  }

  return {
    // 扫描与勾选
    scanned,
    scanning,
    envs,
    extraRoots,
    activeEnv,
    selectedSites,
    selectedDbs,
    dbPassword,
    dbUser,
    dbConnecting,
    dbProbeError,
    targetEngine,
    overwrite,
    applyScan,
    // 任务与进度
    mode,
    importing,
    canceling,
    progressText,
    dbProg,
    elapsed,
    siteReport,
    siteError,
    dbReport,
    dbNotes,
    dbPercent,
    progressTitle,
    progressMessage,
    transferInfo,
    migSteps,
    handleDbProgress,
    cancel,
    runSites,
    runDbs,
  };
});
