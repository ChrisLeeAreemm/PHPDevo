<script setup lang="ts">
import { computed, onMounted } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { useAppStore } from '../stores/app';
import { useMigrateStore, type MigrateDbJob } from '../stores/migrate';
import { errText, type MigrateSiteInput } from '../types/models';

const app = useAppStore();
const migrate = useMigrateStore();

const PRESET_LABELS: Record<string, string> = {
  none: '无',
  thinkphp: 'ThinkPHP',
  laravel: 'Laravel',
  wordpress: 'WordPress',
  codeigniter: 'CodeIgniter',
  yii2: 'Yii2',
  custom: '自定义',
};

const currentEnv = computed(() => migrate.envs[migrate.activeEnv] ?? null);
const selectedSiteCount = computed(() => Object.values(migrate.selectedSites).filter(Boolean).length);
const selectedDbCount = computed(() => Object.values(migrate.selectedDbs).filter(Boolean).length);

function siteKey(e: number, s: number): string {
  return `${e}:${s}`;
}
function dbKey(e: number, d: number, name: string): string {
  return `${e}:${d}:${name}`;
}
function dbServerKey(e: number, d: number): string {
  return `${e}:${d}`;
}

function isSelectable(env: NonNullable<typeof currentEnv.value>, s: number): boolean {
  const site = env.sites[s];
  return !!site && site.exists && !site.conflict;
}

async function doScan() {
  if (migrate.scanning) return;
  migrate.scanning = true;
  try {
    const list = await api.migrateScan(migrate.extraRoots);
    migrate.applyScan(list);
  } catch (err) {
    app.toast('error', '扫描失败', errText(err));
  } finally {
    migrate.scanning = false;
  }
}

async function addRoot() {
  try {
    const picked = await open({ directory: true, multiple: false, title: '选择旧环境的安装目录或 WWW 目录' });
    if (typeof picked !== 'string' || !picked) return;
    if (!migrate.extraRoots.includes(picked)) migrate.extraRoots.push(picked);
    await doScan();
  } catch (err) {
    app.toast('error', '选择目录失败', errText(err));
  }
}

function removeRoot(dir: string) {
  migrate.extraRoots = migrate.extraRoots.filter((x) => x !== dir);
  void doScan();
}

function toggleSite(e: number, i: number) {
  const k = siteKey(e, i);
  migrate.selectedSites[k] = !migrate.selectedSites[k];
}

function toggleAllSites(e: number) {
  const env = migrate.envs[e];
  if (!env) return;
  const keys = env.sites.map((_, i) => i).filter((i) => isSelectable(env, i));
  const allOn = keys.length > 0 && keys.every((i) => migrate.selectedSites[siteKey(e, i)]);
  for (const i of keys) migrate.selectedSites[siteKey(e, i)] = !allOn;
}

function toggleDb(e: number, d: number, name: string) {
  const k = dbKey(e, d, name);
  migrate.selectedDbs[k] = !migrate.selectedDbs[k];
}

function dbSelectedCount(e: number, d: number): number {
  const db = migrate.envs[e]?.db_servers[d];
  if (!db) return 0;
  return db.databases.filter((n) => !!migrate.selectedDbs[dbKey(e, d, n)]).length;
}

function selectAllDbs(e: number, d: number) {
  const db = migrate.envs[e]?.db_servers[d];
  if (!db) return;
  for (const n of db.databases) migrate.selectedDbs[dbKey(e, d, n)] = true;
}

function clearAllDbs(e: number, d: number) {
  const db = migrate.envs[e]?.db_servers[d];
  if (!db) return;
  for (const n of db.databases) migrate.selectedDbs[dbKey(e, d, n)] = false;
}

async function probeDb(e: number, d: number) {
  const db = migrate.envs[e]?.db_servers[d];
  if (!db) return;
  const k = dbServerKey(e, d);
  migrate.dbConnecting[k] = true;
  migrate.dbProbeError[k] = '';
  try {
    const pwd = migrate.dbPassword[k] ?? '';
    const user = (migrate.dbUser[k] ?? '').trim() || 'root';
    const dbs = await api.migrateProbeDb(db.client_exe, db.port, user, pwd);
    migrate.dbUser[k] = user;
    db.reachable = true;
    db.databases = dbs;
    db.used_password = pwd;
    db.error = null;
    for (const n of dbs) migrate.selectedDbs[dbKey(e, d, n)] = true;
    app.toast('success', '已连接旧数据库', `发现 ${dbs.length} 个数据库`);
  } catch (err) {
    migrate.dbProbeError[k] = errText(err);
  } finally {
    migrate.dbConnecting[k] = false;
  }
}

/** 组装当前勾选的站点（仅站点配置） */
function collectSites(): MigrateSiteInput[] {
  const out: MigrateSiteInput[] = [];
  migrate.envs.forEach((env, e) => {
    env.sites.forEach((s, i) => {
      if (migrate.selectedSites[siteKey(e, i)] && s.exists && !s.conflict) {
        out.push({
          name: s.name,
          root: s.root,
          domains: s.domains,
          port: s.port || null,
          php_version: s.php_version,
          rewrite_preset: s.rewrite_preset,
          rewrite_custom: s.rewrite_custom,
          https: s.https,
          kind: s.kind,
        });
      }
    });
  });
  return out;
}

/** 组装当前勾选的数据库任务 */
function collectDbJobs(): MigrateDbJob[] {
  const out: MigrateDbJob[] = [];
  migrate.envs.forEach((env, e) => {
    env.db_servers.forEach((db, d) => {
      const names = db.databases.filter((n) => migrate.selectedDbs[dbKey(e, d, n)]);
      if (names.length) {
        out.push({
          client_exe: db.client_exe,
          dump_exe: db.dump_exe,
          source_port: db.port,
          user: (migrate.dbUser[dbServerKey(e, d)] ?? '').trim() || 'root',
          password: migrate.dbPassword[dbServerKey(e, d)] ?? db.used_password ?? '',
          databases: names,
        });
      }
    });
  });
  return out;
}

function startSites() {
  if (migrate.importing) return;
  const inputs = collectSites();
  if (!inputs.length) {
    app.toast('warn', '还没有选中站点', '请先勾选要迁移的站点');
    return;
  }
  void migrate.runSites(inputs);
}

function startDbs() {
  if (migrate.importing) return;
  const jobs = collectDbJobs();
  if (!jobs.length) {
    app.toast('warn', '还没有选中数据库', '请先勾选要迁移的数据库');
    return;
  }
  void migrate.runDbs(jobs, migrate.targetEngine, migrate.overwrite);
}

onMounted(async () => {
  // 切换页面返回时保留上次扫描结果与勾选，不重置为全选
  if (migrate.scanned) return;
  try {
    const list = await api.runtimeList();
    const hasMysql = list.some((r) => r.id === 'mysql' && r.installed);
    const hasMaria = list.some((r) => r.id === 'mariadb' && r.installed);
    if (!hasMysql && hasMaria) migrate.targetEngine = 'mariadb';
  } catch {
    /* 忽略：默认 mysql */
  }
  await doScan();
});
</script>

<template>
  <div class="page">
    <div class="card">
      <div class="row" style="justify-content: space-between; align-items: flex-start; gap: 12px">
        <div>
          <div class="card-title"><Icon name="migrate" :size="16" /> 迁移助手</div>
          <p class="small muted" style="margin: 4px 0 0">
            把旧环境（phpStudy / XAMPP / WampServer / Laragon / 宝塔）的站点和数据库迁移到 PHPDevo。站点与数据库可分别迁移。
          </p>
        </div>
        <div class="row" style="gap: 8px; flex-shrink: 0">
          <button class="btn btn-sm" :disabled="migrate.scanning" @click="doScan">
            <Icon name="refresh" :size="13" /> {{ migrate.scanning ? '扫描中…' : '重新扫描' }}
          </button>
          <button class="btn btn-sm btn-primary" :disabled="migrate.scanning" @click="addRoot">
            <Icon name="plus" :size="13" /> 添加目录
          </button>
        </div>
      </div>
      <div v-if="migrate.extraRoots.length" class="row" style="gap: 6px; flex-wrap: wrap; margin-top: 10px">
        <span class="tiny muted">额外扫描目录：</span>
        <span v-for="r in migrate.extraRoots" :key="r" class="badge">
          {{ r }}
          <a href="#" style="margin-left: 4px" @click.prevent="removeRoot(r)">×</a>
        </span>
      </div>
    </div>

    <div v-if="migrate.scanned && !migrate.envs.length" class="card empty">
      <Icon name="info" :size="20" />
      <div>未在本机常见位置发现 phpStudy / XAMPP / WampServer / Laragon / 宝塔 环境。</div>
      <div class="small muted">可点击右上角「添加目录」，选择旧环境的安装目录或 WWW 目录进行扫描。</div>
    </div>

    <template v-if="migrate.envs.length">
      <div class="row mig-tabs" style="gap: 8px; flex-wrap: wrap">
        <button
          v-for="(env, i) in migrate.envs"
          :key="env.id + env.root + i"
          class="btn btn-sm"
          :class="{ 'btn-primary': i === migrate.activeEnv }"
          @click="migrate.activeEnv = i"
        >
          {{ env.label }}
          <span class="muted" style="margin-left: 4px">{{ env.sites.length }} 站点</span>
        </button>
      </div>

      <template v-if="currentEnv">
        <div class="card">
          <div class="row" style="justify-content: space-between; gap: 8px; flex-wrap: wrap">
            <div>
              <strong>{{ currentEnv.label }}</strong>
              <div class="tiny muted mono break">{{ currentEnv.root }}</div>
            </div>
            <div class="row" style="gap: 6px; flex-wrap: wrap">
              <span v-if="currentEnv.php_versions.length" class="badge badge-blue">
                原环境 PHP：{{ currentEnv.php_versions.join(' / ') }}
              </span>
            </div>
          </div>
          <div v-for="w in currentEnv.warnings" :key="w" class="alert alert-warn" style="margin-top: 8px">{{ w }}</div>
        </div>

        <!-- 站点迁移（独立模块） -->
        <div class="card">
          <div class="row" style="justify-content: space-between; margin-bottom: 8px">
            <div class="card-title" style="margin: 0"><Icon name="sites" :size="16" /> 站点迁移（{{ currentEnv.sites.length }}）</div>
            <button v-if="currentEnv.sites.length" class="btn btn-sm" @click="toggleAllSites(migrate.activeEnv)">全选 / 取消</button>
          </div>
          <div v-if="!currentEnv.sites.length" class="small muted">未发现站点配置或站点目录。</div>
          <div v-else class="table-wrap">
            <table class="table">
              <thead>
                <tr>
                  <th style="width: 34px"></th>
                  <th>站点</th>
                  <th>域名</th>
                  <th>PHP</th>
                  <th>伪静态</th>
                  <th>说明</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="(s, i) in currentEnv.sites" :key="s.root + i">
                  <td>
                    <input
                      type="checkbox"
                      :checked="!!migrate.selectedSites[siteKey(migrate.activeEnv, i)]"
                      :disabled="!isSelectable(currentEnv, i)"
                      @change="toggleSite(migrate.activeEnv, i)"
                    />
                  </td>
                  <td>
                    <strong>{{ s.name }}</strong>
                    <span class="badge" style="margin-left: 4px">{{ s.kind === 'static' ? '静态' : 'PHP' }}</span>
                    <span v-if="s.https" class="badge badge-green" style="margin-left: 4px">HTTPS</span>
                    <div class="tiny muted break mono">{{ s.root }}</div>
                  </td>
                  <td>
                    <div class="mono small">{{ s.domains.join(', ') }}</div>
                    <div v-if="s.port && s.port !== 80 && s.port !== 443" class="tiny muted">端口 {{ s.port }}</div>
                  </td>
                  <td>
                    <span v-if="s.php_version" class="mono small">{{ s.php_version }}</span>
                    <span v-else class="muted small">自动</span>
                  </td>
                  <td><span class="small">{{ PRESET_LABELS[s.rewrite_preset] ?? s.rewrite_preset }}</span></td>
                  <td>
                    <span v-if="s.conflict" class="badge badge-amber">{{ s.conflict }}</span>
                    <span v-else-if="!s.exists" class="badge badge-red">根目录不存在</span>
                    <span v-else class="badge badge-green">可迁移</span>
                    <div v-for="w in s.warnings" :key="w" class="tiny muted">{{ w }}</div>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
          <div class="mig-action-bar">
            <div class="mig-action-info">
              <span class="small muted">已选 {{ selectedSiteCount }} 个站点 · 只创建站点配置并同步域名，不移动原项目文件</span>
            </div>
            <button
              class="btn btn-primary"
              :disabled="migrate.importing || !selectedSiteCount"
              @click="startSites"
            >
              <span v-if="migrate.mode === 'sites'" class="spin" />
              <Icon v-else name="download" :size="14" />
              {{ migrate.mode === 'sites' ? '正在迁移站点…' : `迁移站点（${selectedSiteCount}）` }}
            </button>
          </div>
        </div>

        <!-- 数据库迁移（独立模块） -->
        <div class="card">
          <div class="card-title mig-db-section-title">
            <Icon name="runtimes" :size="16" /> 数据库迁移
            <span class="tiny muted" style="font-weight: 400">选择要迁移的数据库，可单独执行</span>
          </div>
          <div v-if="!currentEnv.db_servers.length" class="mig-db-empty">
            <Icon name="info" :size="18" />
            <span>未发现旧环境的 MySQL / MariaDB 数据库。</span>
          </div>
          <div
            v-for="(db, d) in currentEnv.db_servers"
            :key="db.client_exe + d"
            class="mig-db-card"
          >
            <div class="mig-db-head">
              <div class="mig-db-head-left">
                <div class="mig-db-icon"><Icon name="runtimes" :size="17" /></div>
                <div class="mig-db-meta">
                  <div class="mig-db-title">
                    <strong>{{ db.engine === 'mariadb' ? 'MariaDB' : 'MySQL' }}</strong>
                    <span class="mig-status" :class="db.reachable ? 'ok' : 'warn'">
                      <i class="mig-status-dot" />{{ db.reachable ? '已连接' : '未连接' }}
                    </span>
                    <span class="mig-port mono">127.0.0.1:{{ db.port }}</span>
                  </div>
                </div>
              </div>
              <div v-if="db.reachable && db.databases.length" class="mig-db-actions">
                <span class="mig-selected-pill">
                  已选 <strong>{{ dbSelectedCount(migrate.activeEnv, d) }}</strong> / {{ db.databases.length }}
                </span>
                <button class="btn btn-sm" @click="selectAllDbs(migrate.activeEnv, d)">全选</button>
                <button
                  class="btn btn-sm"
                  :disabled="dbSelectedCount(migrate.activeEnv, d) === 0"
                  @click="clearAllDbs(migrate.activeEnv, d)"
                >
                  清空
                </button>
              </div>
            </div>

            <div v-if="!db.reachable" class="mig-db-connect">
              <input
                class="input-sm mig-db-user"
                type="text"
                placeholder="账号"
                title="旧数据库账号（默认 root）"
                :value="migrate.dbUser[dbServerKey(migrate.activeEnv, d)] ?? 'root'"
                @input="migrate.dbUser[dbServerKey(migrate.activeEnv, d)] = ($event.target as HTMLInputElement).value"
                @keyup.enter="probeDb(migrate.activeEnv, d)"
              />
              <input
                class="input-sm mig-db-pwd"
                type="password"
                placeholder="旧数据库密码（phpStudy 默认 root，XAMPP / Wamp 为空）"
                :value="migrate.dbPassword[dbServerKey(migrate.activeEnv, d)] ?? ''"
                @input="migrate.dbPassword[dbServerKey(migrate.activeEnv, d)] = ($event.target as HTMLInputElement).value"
                @keyup.enter="probeDb(migrate.activeEnv, d)"
              />
              <button
                class="btn btn-sm btn-primary"
                :disabled="!!migrate.dbConnecting[dbServerKey(migrate.activeEnv, d)]"
                @click="probeDb(migrate.activeEnv, d)"
              >
                <span v-if="migrate.dbConnecting[dbServerKey(migrate.activeEnv, d)]" class="spin" />
                {{ migrate.dbConnecting[dbServerKey(migrate.activeEnv, d)] ? '连接中…' : '连接' }}
              </button>
            </div>
            <div v-if="db.error" class="alert alert-warn" style="margin-top: 10px">{{ db.error }}</div>
            <div
              v-if="migrate.dbProbeError[dbServerKey(migrate.activeEnv, d)]"
              class="alert alert-error"
              style="margin-top: 10px"
            >
              {{ migrate.dbProbeError[dbServerKey(migrate.activeEnv, d)] }}
            </div>
            <div v-if="db.reachable && !db.databases.length" class="mig-db-empty-note">
              已连接，但没有可迁移的数据库。
            </div>
            <template v-if="db.reachable && db.databases.length">
              <div class="mig-db-grid">
                <label
                  v-for="n in db.databases"
                  :key="n"
                  class="mig-db-item"
                  :class="{ selected: !!migrate.selectedDbs[dbKey(migrate.activeEnv, d, n)] }"
                  :title="n"
                >
                  <input
                    type="checkbox"
                    :checked="!!migrate.selectedDbs[dbKey(migrate.activeEnv, d, n)]"
                    @change="toggleDb(migrate.activeEnv, d, n)"
                  />
                  <span class="mono">{{ n }}</span>
                </label>
              </div>
              <div class="mig-db-foot tiny muted">
                共 {{ db.databases.length }} 个数据库，点击卡片勾选要迁移的库。
              </div>
            </template>
          </div>
          <div class="mig-action-bar mig-db-toolbar">
            <div class="mig-action-options">
              <div class="mig-opt">
                <span class="mig-opt-label">导入到</span>
                <select v-model="migrate.targetEngine" class="input-sm" :disabled="migrate.importing">
                  <option value="mysql">MySQL</option>
                  <option value="mariadb">MariaDB</option>
                </select>
              </div>
              <label class="checkbox mig-opt-check">
                <input v-model="migrate.overwrite" type="checkbox" :disabled="migrate.importing" />
                覆盖同名数据库
              </label>
            </div>
            <div class="mig-run">
              <span class="mig-count">已选 <strong>{{ selectedDbCount }}</strong> 个数据库</span>
              <button
                class="btn btn-primary mig-run-btn"
                :disabled="migrate.importing || !selectedDbCount"
                @click="startDbs"
              >
                <span v-if="migrate.mode === 'dbs'" class="spin" />
                <Icon v-else name="download" :size="14" />
                {{ migrate.mode === 'dbs' ? '正在迁移数据库…' : `迁移数据库（${selectedDbCount}）` }}
              </button>
            </div>
          </div>
        </div>

        <!-- 迁移进度（动画进度条 + 阶段指示） -->
        <div v-if="migrate.importing" class="card mig-progress-card">
          <div class="row" style="justify-content: space-between; align-items: center; gap: 8px">
            <div class="card-title" style="margin: 0">
              <span class="mig-spinner" aria-hidden="true" />
              {{ migrate.progressTitle }}
            </div>
            <div class="row" style="gap: 10px; align-items: center">
              <span class="tiny muted">已用时 {{ migrate.elapsed }} 秒</span>
              <button
                v-if="migrate.mode === 'dbs'"
                class="btn btn-sm"
                :disabled="migrate.canceling"
                @click="migrate.cancel()"
              >
                <span v-if="migrate.canceling" class="spin" />
                {{ migrate.canceling ? '正在取消…' : '取消迁移' }}
              </button>
            </div>
          </div>
          <div class="mig-progress-msg">{{ migrate.progressMessage }}</div>
          <div class="mig-bar" :class="{ 'mig-bar-indeterminate': !migrate.dbProg }">
            <div v-if="migrate.dbProg" class="mig-bar-fill" :style="{ width: migrate.dbPercent + '%' }" />
          </div>
          <template v-if="migrate.dbProg">
            <div class="mig-steps">
              <span
                v-for="st in migrate.migSteps"
                :key="st.key"
                class="mig-step"
                :class="{ active: st.active, done: st.done, failed: st.failed }"
              >
                <i class="mig-dot" />{{ st.label }}
              </span>
            </div>
            <div class="tiny muted">
              数据库 {{ Math.min(Math.max(migrate.dbProg.index, 1), migrate.dbProg.total) }}/{{ migrate.dbProg.total }}
              <template v-if="migrate.dbProg.db"> · <span class="mono">{{ migrate.dbProg.db }}</span></template>
            </div>
          </template>
          <div v-else-if="migrate.mode === 'sites'" class="tiny muted">正在创建站点配置、重载引擎并同步 hosts…</div>
        </div>

        <!-- 站点迁移结果 -->
        <div v-if="migrate.siteError || migrate.siteReport" class="card">
          <div class="card-title"><Icon name="check" :size="16" /> 站点迁移结果</div>
          <div v-if="migrate.siteError" class="alert alert-error">{{ migrate.siteError }}</div>
          <template v-if="migrate.siteReport">
            <div class="small" style="margin: 6px 0">
              成功导入 <strong>{{ migrate.siteReport.created.length }}</strong> 个，跳过 {{ migrate.siteReport.skipped.length }} 个
            </div>
            <div v-for="s in migrate.siteReport.created" :key="s.id" class="mig-result-row">
              <span class="badge badge-green">已创建</span>
              <strong>{{ s.name }}</strong>
              <span class="mono small">{{ s.hosts.join(', ') || `端口 ${s.listen_port}` }}</span>
              <span class="tiny muted break">{{ s.root }}</span>
            </div>
            <div v-for="(sk, i) in migrate.siteReport.skipped" :key="i" class="mig-result-row">
              <span class="badge badge-amber">跳过</span>
              <strong>{{ sk.name || '（未命名）' }}</strong>
              <span class="small">{{ sk.reason }}</span>
            </div>
            <div v-for="w in migrate.siteReport.warnings" :key="w" class="alert alert-warn" style="margin-top: 6px">{{ w }}</div>
            <div v-if="migrate.siteReport.need_install.length" class="alert alert-info" style="margin-top: 6px">
              以下 PHP 版本需要安装后重新迁移：{{ migrate.siteReport.need_install.join('、') }}（到「运行时 → PHP」安装）
            </div>
          </template>
        </div>

        <!-- 数据库迁移结果 -->
        <div v-if="migrate.dbReport" class="card">
          <div class="card-title"><Icon name="check" :size="16" /> 数据库迁移结果</div>
          <div v-for="n in migrate.dbNotes" :key="n" class="alert alert-info">{{ n }}</div>
          <div v-for="(r, i) in migrate.dbReport" :key="i" class="mig-result-row">
            <span class="badge" :class="r.status === 'imported' ? 'badge-green' : r.status === 'skipped' ? 'badge-amber' : 'badge-red'">
              {{ r.status === 'imported' ? '已导入' : r.status === 'skipped' ? '跳过' : '失败' }}
            </span>
            <strong class="mono">{{ r.name }}</strong>
            <span class="small">{{ r.message }}</span>
          </div>
          <div v-if="migrate.dbReport.length === 0" class="small muted">暂无结果</div>
        </div>
      </template>
    </template>
  </div>
</template>

<style scoped>
.mig-tabs {
  margin-bottom: 12px;
}
/* 选中标签为蓝底白字，内部计数不能再用灰色（对比度不足） */
.mig-tabs .btn-primary .muted {
  color: rgba(255, 255, 255, 0.86);
}
.mig-db-section-title {
  flex-wrap: wrap;
  gap: 6px;
}
.mig-db-empty {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 14px;
  border: 1px dashed var(--border, #e2e8f0);
  border-radius: 10px;
  color: var(--text-2, #475569);
  font-size: 13px;
}
.mig-db-card {
  border: 1px solid var(--border, #e2e8f0);
  border-radius: 12px;
  padding: 14px;
  margin-top: 12px;
  background: var(--panel, #fff);
  transition: border-color 0.2s, box-shadow 0.2s;
}
.mig-db-card:hover {
  border-color: var(--border-strong, #cbd5e1);
  box-shadow: 0 2px 12px rgba(15, 23, 42, 0.06);
}
.mig-db-head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 12px;
  flex-wrap: wrap;
}
.mig-db-head-left {
  display: flex;
  gap: 11px;
  align-items: flex-start;
  min-width: 0;
  flex: 1;
}
.mig-db-icon {
  width: 36px;
  height: 36px;
  border-radius: 10px;
  background: rgba(37, 99, 235, 0.1);
  color: var(--primary, #2563eb);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  margin-top: 1px;
}
.mig-db-meta {
  min-width: 0;
  flex: 1;
}
.mig-db-title {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 14px;
}
.mig-status {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  padding: 1px 8px;
  border-radius: 999px;
  line-height: 1.6;
}
.mig-status.ok {
  background: var(--success-soft, rgba(22, 163, 74, 0.12));
  color: var(--success, #15803d);
}
.mig-status.warn {
  background: var(--warn-soft, rgba(217, 119, 6, 0.13));
  color: var(--warn, #b45309);
}
.mig-status-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}
.mig-port {
  font-size: 11px;
  color: var(--text-2, #475569);
  background: rgba(100, 116, 139, 0.1);
  padding: 1px 8px;
  border-radius: 6px;
}
.mig-db-path {
  margin-top: 3px;
}
.mig-db-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  flex-shrink: 0;
}
.mig-selected-pill {
  font-size: 12px;
  padding: 4px 10px;
  border-radius: 999px;
  background: rgba(37, 99, 235, 0.1);
  color: var(--primary, #2563eb);
  font-variant-numeric: tabular-nums;
}
.mig-db-connect {
  display: grid;
  grid-template-columns: 104px minmax(0, 1fr) auto;
  gap: 10px;
  align-items: center;
  margin-top: 12px;
  padding: 10px;
  border: 1px solid var(--border, #e7e9ef);
  border-radius: 10px;
  background: var(--panel-2, #f7f8fa);
}
.mig-db-user {
  width: 100%;
  min-width: 0;
}
.mig-db-pwd {
  width: 100%;
  min-width: 0;
}
.mig-db-connect > .btn {
  min-width: 64px;
  justify-content: center;
}
@media (max-width: 620px) {
  .mig-db-connect {
    grid-template-columns: 1fr;
  }
  .mig-db-connect > .btn {
    width: 100%;
  }
}
.mig-db-empty-note {
  margin-top: 10px;
  font-size: 12px;
  color: var(--text-2, #475569);
}
.mig-db-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(188px, 1fr));
  gap: 8px;
  margin-top: 12px;
  max-height: 250px;
  overflow: auto;
  padding: 2px;
}
.mig-db-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border: 1px solid var(--border, #e2e8f0);
  border-radius: 8px;
  background: var(--panel, #fff);
  cursor: pointer;
  min-width: 0;
  user-select: none;
  transition: border-color 0.16s ease, background 0.16s ease, box-shadow 0.16s ease;
}
.mig-db-item:hover {
  border-color: rgba(37, 99, 235, 0.45);
  background: rgba(37, 99, 235, 0.04);
}
.mig-db-item.selected {
  border-color: var(--primary, #2563eb);
  background: rgba(37, 99, 235, 0.07);
  box-shadow: 0 0 0 1px rgba(37, 99, 235, 0.35) inset;
}
.mig-db-item input {
  margin: 0;
  accent-color: var(--primary, #2563eb);
  flex-shrink: 0;
}
.mig-db-item span {
  font-size: 12px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.mig-db-foot {
  margin-top: 8px;
}
.mig-result-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  padding: 4px 0;
}

/* ---------- 迁移进度动画 ---------- */
.mig-progress-card .card-title {
  display: flex;
  align-items: center;
  gap: 8px;
}
.mig-spinner {
  display: inline-block;
  width: 14px;
  height: 14px;
  border: 2px solid var(--border, #e5e7eb);
  border-top-color: var(--primary, #2563eb);
  border-radius: 50%;
  animation: mig-spin 0.8s linear infinite;
  flex-shrink: 0;
}
@keyframes mig-spin {
  to {
    transform: rotate(360deg);
  }
}
.mig-progress-msg {
  font-size: 13px;
  margin: 8px 0 10px;
  word-break: break-all;
}
.mig-bar {
  position: relative;
  height: 8px;
  border-radius: 999px;
  background: rgba(100, 116, 139, 0.16);
  overflow: hidden;
}
.mig-bar-fill {
  position: relative;
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, #3b82f6, #22c1c3);
  transition: width 0.45s cubic-bezier(0.4, 0, 0.2, 1);
  overflow: hidden;
}
.mig-bar-fill::after {
  content: '';
  position: absolute;
  inset: 0;
  background: linear-gradient(100deg, transparent 20%, rgba(255, 255, 255, 0.55) 50%, transparent 80%);
  transform: translateX(-100%);
  animation: mig-shine 1.4s ease-in-out infinite;
}
@keyframes mig-shine {
  to {
    transform: translateX(100%);
  }
}
.mig-bar-indeterminate::before {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  width: 35%;
  border-radius: 999px;
  background: linear-gradient(90deg, #3b82f6, #22c1c3);
  animation: mig-slide 1.2s cubic-bezier(0.4, 0, 0.2, 1) infinite;
}
@keyframes mig-slide {
  0% {
    left: -35%;
  }
  100% {
    left: 100%;
  }
}
.mig-steps {
  display: flex;
  gap: 16px;
  flex-wrap: wrap;
  margin: 10px 0 6px;
}
.mig-step {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--muted, #6b7280);
  transition: color 0.2s;
}
.mig-dot {
  display: inline-block;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--border, #cbd5e1);
  transition: background 0.25s;
}
.mig-step.done {
  color: var(--success, #15803d);
}
.mig-step.done .mig-dot {
  background: #22c55e;
}
.mig-step.active {
  color: var(--primary, #2563eb);
  font-weight: 600;
}
.mig-step.active .mig-dot {
  background: var(--primary, #2563eb);
  animation: mig-pulse 1.2s ease-out infinite;
}
.mig-step.failed {
  color: var(--danger, #b91c1c);
  font-weight: 600;
}
.mig-step.failed .mig-dot {
  background: #ef4444;
}
@keyframes mig-pulse {
  0% {
    box-shadow: 0 0 0 0 rgba(37, 99, 235, 0.5);
  }
  100% {
    box-shadow: 0 0 0 7px rgba(37, 99, 235, 0);
  }
}
<
.mig-action-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px 16px;
  margin-top: 14px;
  padding: 12px 14px;
  border: 1px solid var(--border, #e2e8f0);
  border-radius: 12px;
  background: var(--panel-2, #f7f8fa);
}
.mig-action-bar > .btn {
  flex-shrink: 0;
  margin-left: auto;
  min-width: 148px;
  justify-content: center;
}
.mig-action-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}
.mig-action-options {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px 18px;
  flex: 1;
  min-width: 0;
}
.mig-opt {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}
.mig-opt-label {
  font-size: 12.5px;
  color: var(--text-2, #4b5563);
  white-space: nowrap;
}
.mig-opt-check {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  color: var(--text-2, #4b5563);
  white-space: nowrap;
  cursor: pointer;
}
.mig-run {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-shrink: 0;
  margin-left: auto;
}
.mig-count {
  font-size: 12px;
  color: var(--text-2, #4b5563);
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}
.mig-count strong {
  color: var(--text, #111827);
}
.mig-run-btn {
  min-width: 168px;
  justify-content: center;
}
@media (max-width: 720px) {
  .mig-run {
    width: 100%;
    justify-content: space-between;
  }
  .mig-run-btn {
    flex: 1;
    min-width: 0;
  }
}
</style>
