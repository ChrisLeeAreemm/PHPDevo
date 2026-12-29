<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { useAppStore } from '../stores/app';
import { useBackupStore } from '../stores/backup';
import { confirmAction } from '../utils/confirm';
import {
  errText,
  formatBytes,
  type BackupEntry,
  type BackupInspect,
  type BackupManifest,
  type BackupOptions,
} from '../types/models';

const app = useAppStore();
const backup = useBackupStore();

const preview = ref<BackupInspect | null>(null);
const restoreDatabases = ref(true);

/** 一键备份四个可选项（首次进入默认全选；之后恢复上次勾选并持久化到 localStorage） */
const backupOptions = reactive<BackupOptions>({ ...backup.options });
watch(
  backupOptions,
  () => {
    backup.saveOptions({ ...backupOptions });
  },
  { deep: true, flush: 'sync' },
);
const noneSelected = computed(
  () =>
    !backupOptions.sites &&
    !backupOptions.config &&
    !backupOptions.databases &&
    !backupOptions.hosts,
);
const allSelected = computed(
  () =>
    backupOptions.sites &&
    backupOptions.config &&
    backupOptions.databases &&
    backupOptions.hosts,
);

function toggleAll() {
  if (backup.busy) return;
  const v = !allSelected.value;
  backupOptions.sites = v;
  backupOptions.config = v;
  backupOptions.databases = v;
  backupOptions.hosts = v;
}

const entries = computed(() => backup.list?.entries ?? []);
const backupDir = computed(() => backup.list?.dir ?? '');

/** 一键备份 / 历史操作按钮的禁用态：备份/恢复进行中，或删除备份进行中 */
const actionBusy = computed(() => backup.busy || backup.deleting);

/** Esc 关闭恢复预览弹窗（弹窗打开且没有任务进行中） */
function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && preview.value && !backup.busy) {
    e.preventDefault();
    closePreview();
  }
}

onMounted(async () => {
  window.addEventListener('keydown', onKeydown);
  await backup.loadList();
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown);
});

function kindLabel(kind: string): string {
  if (kind === 'pre-restore') return '恢复前自动备份';
  if (kind === 'manual') return '手动备份';
  return '备份文件';
}

function dbCount(entry: BackupEntry): number {
  return entry.manifest?.databases.length ?? 0;
}

function dbListLabel(dbs: { engine: string; name: string; bytes: number }[]): string {
  return dbs.map((d) => `${d.engine} / ${d.name}`).join('、');
}

/** 备份清单的摘要文案：按实际包含条目展示 */
function manifestSummary(m: BackupManifest): string {
  const inc = Array.isArray(m.included) ? m.included : [];
  if (!inc.length) {
    return `${m.sites_count} 站点 · ${m.databases.length} 数据库`;
  }
  const parts: string[] = [];
  if (inc.includes('sites')) parts.push(`${m.sites_count} 站点与设置`);
  if (inc.includes('config')) parts.push(m.ssl_included ? '配置与证书' : '配置');
  if (inc.includes('databases')) parts.push(`${m.databases.length} 数据库`);
  if (inc.includes('hosts')) parts.push('hosts 快照');
  return parts.join(' · ') || '仅清单';
}

function entrySummary(entry: BackupEntry): string {
  return entry.manifest ? manifestSummary(entry.manifest) : '';
}

async function doBackup() {
  if (actionBusy.value || noneSelected.value) return;
  await backup.runBackup({ ...backupOptions });
}

async function openDir() {
  try {
    if (backupDir.value) await api.appRevealPath(backupDir.value);
  } catch (e) {
    app.toast('error', '无法打开备份目录', errText(e));
  }
}

async function revealEntry(e: BackupEntry) {
  try {
    await api.appRevealPath(e.path);
  } catch (err) {
    app.toast('error', '无法定位备份文件', errText(err));
  }
}

/** 定位上次恢复结果中的安全备份文件 */
async function revealSafetyBackup() {
  const path = backup.lastRestore?.safety_backup;
  if (!path) return;
  try {
    await api.appRevealPath(path);
  } catch (err) {
    app.toast('error', '无法定位安全备份', errText(err));
  }
}

async function openPreview(path: string) {
  if (actionBusy.value) return;
  const ok = await backup.inspectPath(path);
  if (!ok || !backup.inspect) return;
  // store 中的对象是响应式的，这里取一份用于弹窗展示
  preview.value = JSON.parse(JSON.stringify(backup.inspect)) as BackupInspect;
  restoreDatabases.value = preview.value.databases.length > 0;
}

async function pickBackupFile() {
  if (actionBusy.value) return;
  try {
    const picked = await open({
      multiple: false,
      title: '选择 PHPDevo 备份文件',
      filters: [{ name: 'PHPDevo 备份', extensions: ['zip'] }],
    });
    if (typeof picked === 'string' && picked) await openPreview(picked);
  } catch (e) {
    app.toast('error', '选择备份文件失败', errText(e));
  }
}

function closePreview() {
  preview.value = null;
  backup.clearInspect();
}

async function confirmRestore() {
  const p = preview.value;
  if (!p || backup.busy) return;
  const withDb = p.databases.length > 0 && restoreDatabases.value;
  const dbLine =
    p.databases.length > 0
      ? withDb
        ? `\n数据库：${dbListLabel(p.databases)}（将覆盖同名数据库）`
        : '\n数据库：不恢复（仅恢复站点与配置）'
      : '';
  const ok = await confirmAction(
    `将恢复到 ${p.manifest.created_at} 的备份：\n站点 ${p.sites.length} 个，配置与证书${p.has_ssl ? '（含 HTTPS 证书）' : ''}${dbLine}\n\n恢复前会自动备份当前环境并停止运行中的服务，完成后按原状态重启。是否继续？`,
    { title: '确认恢复备份', okLabel: '开始恢复', cancelLabel: '取消' },
  );
  if (!ok) return;
  preview.value = null;
  await backup.runRestore(p.path, withDb);
}

async function deleteEntry(e: BackupEntry) {
  if (actionBusy.value) return;
  const ok = await confirmAction(
    `将删除备份文件 ${e.file_name}，此操作不可撤销。`,
    { title: '删除备份', okLabel: '删除' },
  );
  if (!ok) return;
  await backup.deleteBackup(e.path);
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>一键备份站点、设置、配置、HTTPS 证书与数据库；需要时从备份一键恢复。</p>
      </div>
    </div>

    <!-- 进度 -->
    <div v-if="backup.busy" class="card backup-progress-card">
      <div class="row" style="justify-content: space-between; gap: 8px">
        <div class="card-title" style="margin: 0">
          <span class="backup-spinner" aria-hidden="true" />
          {{ backup.title }}
        </div>
        <div class="row" style="gap: 10px">
          <span v-if="backup.percent != null" class="badge badge-blue">{{ backup.percent }}%</span>
          <span class="tiny muted">已用时 {{ backup.elapsed }} 秒</span>
        </div>
      </div>
      <div class="small" style="margin: 8px 0 6px">{{ backup.message }}</div>
      <div class="progress" :class="{ indeterminate: backup.percent == null }">
        <span v-if="backup.percent != null" :style="{ width: Math.max(2, backup.percent) + '%' }" />
      </div>
      <div class="tiny muted" style="margin-top: 8px">
        任务进行中请勿退出程序；恢复过程会先自动备份当前环境。
      </div>
    </div>

    <!-- 一键备份 -->
    <div class="card">
      <div class="card-title">
        <Icon name="backup" /> 一键备份
        <span class="spacer" />
        <span v-if="backupDir" class="tiny muted mono backup-path" :title="backupDir">{{ backupDir }}</span>
      </div>
      <div class="backup-head">
        <div>
          <div class="backup-sub">选择本次要备份的内容</div>
          <div class="tiny muted">默认全选，可单独取消；至少保留一项。</div>
        </div>
        <button
          type="button"
          class="btn btn-sm backup-opt-all"
          :disabled="actionBusy"
          @click="toggleAll"
        >
          {{ allSelected ? '清空' : '全选' }}
        </button>
      </div>
      <div class="backup-opts">
        <label class="backup-opt" :class="{ off: !backupOptions.sites }">
          <input v-model="backupOptions.sites" type="checkbox" :disabled="backup.busy" />
          <span class="backup-opt-text">
            <span class="backup-opt-title">站点与设置</span>
            <span class="backup-opt-desc">sites.json / settings.json / 自定义配置锁定清单</span>
          </span>
        </label>
        <label class="backup-opt" :class="{ off: !backupOptions.config }">
          <input v-model="backupOptions.config" type="checkbox" :disabled="backup.busy" />
          <span class="backup-opt-text">
            <span class="backup-opt-title">配置与 HTTPS 证书</span>
            <span class="backup-opt-desc">
              引擎、PHP、数据库、Redis 配置与 <span class="mono">config/ssl</span> 证书（含根 CA）
            </span>
          </span>
        </label>
        <label class="backup-opt" :class="{ off: !backupOptions.databases }">
          <input v-model="backupOptions.databases" type="checkbox" :disabled="backup.busy" />
          <span class="backup-opt-text">
            <span class="backup-opt-title">数据库</span>
            <span class="backup-opt-desc">
              MySQL / MariaDB 全部用户数据库（SQL 导出，含例程、触发器、事件）
            </span>
          </span>
        </label>
        <label class="backup-opt" :class="{ off: !backupOptions.hosts }">
          <input v-model="backupOptions.hosts" type="checkbox" :disabled="backup.busy" />
          <span class="backup-opt-text">
            <span class="backup-opt-title">hosts 快照</span>
            <span class="backup-opt-desc">hosts 标记块条目</span>
          </span>
        </label>
      </div>
      <div class="backup-excl">
        <div class="backup-excl-title">不包含</div>
        <div class="backup-excl-items">
          <span>运行时二进制与站点源码</span>
          <span>日志、下载缓存与备份目录本身</span>
          <span>数据库物理文件</span>
          <span>运行时安装记录等机器绑定状态</span>
        </div>
        <div class="tiny muted backup-note">
          备份以单个 zip 保存到数据目录的 <span class="mono">backups/</span> 下；勾选数据库且数据库未运行时，会自动启动导出并在完成后恢复原状。
        </div>
        <div class="tiny backup-secret-note">
          <Icon name="warning" :size="13" />
          <span>备份文件包含 HTTPS 证书私钥（config/ssl），请妥善保管，不要分享给他人。</span>
        </div>
      </div>
      <div class="row-wrap backup-actions">
        <button
          class="btn btn-primary btn-sm"
          :disabled="actionBusy || noneSelected"
          :title="noneSelected ? '请至少勾选一项要备份的内容' : ''"
          @click="doBackup"
        >
          <span v-if="backup.busy && backup.kind === 'backup'" class="spin" />
          <Icon v-else name="backup" :size="13" />
          立即备份
        </button>
        <button class="btn btn-sm" :disabled="actionBusy || !backupDir" @click="openDir">
          <Icon name="folder" :size="13" /> 打开备份目录
        </button>
        <button class="btn btn-sm" :disabled="actionBusy || backup.loadingList" @click="backup.loadList()">
          <span v-if="backup.loadingList" class="spin" /><Icon v-else name="refresh" :size="13" /> 刷新列表
        </button>
        <span v-if="noneSelected" class="tiny backup-none-hint">
          请至少勾选一项要备份的内容
        </span>
      </div>
      <div v-if="backup.lastBackup" class="alert alert-success" style="margin-top: 12px">
        <Icon name="check" :size="15" />
        <div>
          <div><strong>上次备份完成</strong>：{{ backup.lastBackup.file_name }}</div>
          <div class="small">
            {{ formatBytes(backup.lastBackup.size) }} · {{ manifestSummary(backup.lastBackup.manifest) }} · 用时
            {{ (backup.lastBackup.duration_ms / 1000).toFixed(1) }} 秒
          </div>
          <div class="tiny muted mono break">{{ backup.lastBackup.path }}</div>
          <div v-if="backup.lastBackup.warnings?.length" class="small" style="margin-top: 4px; color: var(--warn)">
            <div v-for="(w, i) in backup.lastBackup.warnings" :key="i">提示：{{ w }}</div>
          </div>
        </div>
      </div>
    </div>

    <!-- 从文件恢复 -->
    <div class="card">
      <div class="card-title"><Icon name="upload" /> 从文件恢复</div>
      <p class="small muted" style="margin: 0 0 10px">
        选择任意位置保存的 PHPDevo 备份 zip（也可以从下方历史记录直接恢复）。恢复前会先展示备份内容并生成当前环境的安全备份。
      </p>
      <div class="row-wrap">
        <button class="btn btn-sm" :disabled="actionBusy || backup.inspecting" @click="pickBackupFile">
          <span v-if="backup.inspecting" class="spin" /><Icon v-else name="folder" :size="13" />
          选择备份文件…
        </button>
        <span class="tiny muted">支持本页面生成的 phpdevo-backup-*.zip 与 pre-restore-*.zip</span>
      </div>
    </div>

    <!-- 备份历史 -->
    <div class="card">
      <div class="card-title">
        <Icon name="logs" /> 备份历史
        <span class="spacer" />
        <span class="badge">{{ entries.length }} 份</span>
      </div>
      <div v-if="!entries.length && !backup.loadingList" class="empty">
        还没有备份，点击上方「立即备份」创建第一份。
      </div>
      <div v-else class="table-wrap">
        <table class="table">
          <thead>
            <tr>
              <th>文件</th>
              <th>类型</th>
              <th>时间</th>
              <th>大小</th>
              <th>内容</th>
              <th style="width: 210px">操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="e in entries" :key="e.path">
              <td>
                <div class="mono break">{{ e.file_name }}</div>
                <div v-if="!e.valid" class="tiny" style="color: var(--danger)">{{ e.error }}</div>
              </td>
              <td>
                <span class="badge" :class="e.kind === 'pre-restore' ? 'badge-violet' : ''">
                  {{ kindLabel(e.kind) }}
                </span>
              </td>
              <td class="small">{{ e.modified_at }}</td>
              <td class="small">{{ formatBytes(e.size) }}</td>
              <td class="small">
                <template v-if="e.valid && e.manifest">
                  {{ entrySummary(e) }}
                </template>
                <span v-else class="tiny muted">无法读取清单</span>
              </td>
              <td>
                <div class="actions">
                  <button
                    class="btn btn-sm btn-primary"
                    :disabled="actionBusy || !e.valid"
                    @click="openPreview(e.path)"
                  >
                    恢复
                  </button>
                  <button class="btn btn-sm" :disabled="actionBusy" @click="revealEntry(e)">
                    位置
                  </button>
                  <button
                    class="btn btn-sm btn-danger"
                    :disabled="actionBusy"
                    :aria-busy="backup.deleting"
                    @click="deleteEntry(e)"
                  >
                    删除
                  </button>
                </div>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </div>

    <!-- 上次恢复结果 -->
    <div v-if="backup.lastRestore" class="card">
      <div class="card-title">
        <Icon name="check" /> 上次恢复结果
        <span class="spacer" />
        <span class="tiny muted">用时 {{ (backup.lastRestore.duration_ms / 1000).toFixed(1) }} 秒</span>
      </div>
      <dl class="kv">
        <dt>恢复站点</dt>
        <dd>{{ backup.lastRestore.sites_count }} 个</dd>
        <dt>配置文件</dt>
        <dd>
          设置{{ backup.lastRestore.settings_restored ? '已恢复' : '未包含' }} ·
          自定义配置{{ backup.lastRestore.custom_configs_restored ? '已恢复' : '未包含' }} ·
          HTTPS 证书{{ backup.lastRestore.ssl_restored ? '已恢复' : '未包含' }}
        </dd>
        <dt>恢复前安全备份</dt>
        <dd class="backup-safety">
          <span class="mono break backup-safety-path">{{ backup.lastRestore.safety_backup }}</span>
          <button
            type="button"
            class="btn btn-sm backup-safety-reveal"
            title="在资源管理器中定位安全备份"
            aria-label="在资源管理器中定位安全备份"
            @click="revealSafetyBackup"
          >
            <Icon name="folder" :size="13" /> 定位
          </button>
        </dd>
        <dt>重启的服务</dt>
        <dd>
          <template v-if="backup.lastRestore.restarted.length">
            <span v-for="r in backup.lastRestore.restarted" :key="r" class="badge badge-green backup-chip">{{ r }}</span>
          </template>
          <span v-else class="muted">无（恢复前没有运行中的服务）</span>
        </dd>
      </dl>

      <template v-if="backup.lastRestore.databases.length">
        <div class="backup-sub" style="margin-top: 12px">数据库</div>
        <div class="table-wrap" style="margin-top: 6px">
          <table class="table">
            <thead>
              <tr>
                <th>引擎</th>
                <th>数据库</th>
                <th>结果</th>
                <th>说明</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="d in backup.lastRestore.databases" :key="d.engine + '/' + d.name">
                <td>{{ d.engine === 'mariadb' ? 'MariaDB' : 'MySQL' }}</td>
                <td class="mono">{{ d.name }}</td>
                <td>
                  <span
                    class="badge"
                    :class="d.status === 'restored' ? 'badge-green' : d.status === 'failed' ? 'badge-red' : 'badge-amber'"
                  >
                    {{ d.status === 'restored' ? '已恢复' : d.status === 'failed' ? '失败' : '跳过' }}
                  </span>
                </td>
                <td class="small">{{ d.message || '—' }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>

      <div v-if="backup.lastRestore.warnings.length" class="alert alert-warn" style="margin-top: 12px">
        <Icon name="warning" :size="15" />
        <div>
          <div><strong>提示</strong></div>
          <div v-for="(w, i) in backup.lastRestore.warnings" :key="i" class="small">· {{ w }}</div>
        </div>
      </div>
    </div>

    <!-- 恢复预览弹窗 -->
    <div v-if="preview" class="modal-mask" @click.self="closePreview">
      <div
        class="modal backup-modal"
        role="dialog"
        aria-modal="true"
        aria-label="恢复备份预览"
      >
        <div class="modal-head">
          <span><Icon name="backup" :size="15" /> 恢复备份预览</span>
          <span class="spacer" />
          <button
            class="btn btn-ghost btn-icon"
            aria-label="关闭恢复预览"
            title="关闭（Esc）"
            :disabled="backup.busy"
            @click="closePreview"
          >
            <Icon name="close" :size="14" />
          </button>
        </div>
        <div class="modal-body">
          <dl class="kv">
            <dt>备份文件</dt>
            <dd class="mono break">{{ preview.file_name }}（{{ formatBytes(preview.size) }}）</dd>
            <dt>备份时间</dt>
            <dd>{{ preview.manifest.created_at }} · {{ kindLabel(preview.manifest.kind) }} · PHPDevo {{ preview.manifest.app_version }}</dd>
            <dt>来源数据目录</dt>
            <dd class="mono break">{{ preview.manifest.data_root || '—' }}</dd>
            <dt>内容</dt>
            <dd>
              {{ preview.sites.length }} 个站点 · {{ preview.databases.length }} 个数据库 ·
              设置{{ preview.has_settings ? '包含' : '未包含' }} · 证书{{ preview.has_ssl ? '包含' : '未包含' }}
            </dd>
          </dl>

          <div v-for="(w, i) in preview.warnings" :key="i" class="alert alert-warn" style="margin-top: 8px">
            <Icon name="warning" :size="15" />
            <div class="small">{{ w }}</div>
          </div>

          <div class="backup-sub" style="margin-top: 14px">站点（{{ preview.sites.length }}）</div>
          <div v-if="preview.sites.length" class="table-wrap" style="margin-top: 6px">
            <table class="table">
              <thead>
                <tr><th>名称</th><th>类型</th><th>域名</th></tr>
              </thead>
              <tbody>
                <tr v-for="s in preview.sites" :key="s.id">
                  <td>{{ s.name }} <span class="tiny muted mono">{{ s.id }}</span></td>
                  <td>{{ s.kind }}</td>
                  <td class="small mono break">{{ s.hosts.join(', ') || '—' }}</td>
                </tr>
              </tbody>
            </table>
          </div>
          <div v-else class="small muted" style="margin-top: 6px">
            备份未包含站点配置：恢复时保留当前站点；若备份中的站点列表为空，恢复后仅保留内置默认站点。
          </div>

          <div class="backup-sub" style="margin-top: 14px">数据库（{{ preview.databases.length }}）</div>
          <ul v-if="preview.databases.length" class="backup-list" style="margin-top: 4px">
            <li v-for="d in preview.databases" :key="d.engine + '/' + d.name">
              <span class="mono">{{ d.engine === 'mariadb' ? 'MariaDB' : 'MySQL' }} / {{ d.name }}</span>
              <span class="tiny muted"> · 导出 {{ formatBytes(d.bytes) }}</span>
            </li>
          </ul>
          <div v-else class="small muted" style="margin-top: 6px">备份不包含数据库。</div>

          <div style="margin-top: 14px">
            <label v-if="preview.databases.length" class="checkbox">
              <input v-model="restoreDatabases" type="checkbox" :disabled="backup.busy" />
              同时恢复数据库（覆盖同名数据库，不影响备份中未包含的库）
            </label>
            <div class="tiny muted" style="margin-top: 8px">
              恢复前会自动生成当前环境的备份（pre-restore-*.zip）；过程中会停止运行中的服务，完成后按原状态重启（开启 hosts 自动同步时才写入 hosts）。
              数据库 root 密码保留本机当前设置，不会随备份覆盖。
            </div>
            <div class="tiny backup-secret-note" style="margin-top: 8px">
              <Icon name="warning" :size="13" />
              <span>备份文件包含 HTTPS 证书私钥（config/ssl），请妥善保管，不要分享给他人。</span>
            </div>
          </div>
        </div>
        <div class="modal-foot">
          <button class="btn" :disabled="backup.busy" @click="closePreview">取消</button>
          <button class="btn btn-primary" :disabled="backup.busy" @click="confirmRestore">
            <Icon name="check" :size="13" /> 确认恢复
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.backup-modal {
  width: min(720px, 94vw);
}
.backup-sub {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2);
  margin-bottom: 4px;
}
.backup-list {
  margin: 0;
  padding-left: 18px;
  line-height: 1.7;
  color: var(--text-2);
}
.backup-path {
  max-width: 46%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.backup-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 8px;
}
.backup-opt-all {
  padding: 2px 10px;
  font-size: 12px;
  flex-shrink: 0;
}
.backup-opts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}
@media (max-width: 980px) {
  .backup-opts {
    grid-template-columns: 1fr;
  }
}
.backup-opt {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--panel);
  cursor: pointer;
  user-select: none;
  transition: border-color 0.15s, background 0.15s, opacity 0.15s;
}
.backup-opt:hover {
  border-color: var(--border-strong);
}
.backup-opt.off {
  background: transparent;
}
.backup-opt.off .backup-opt-text {
  opacity: 0.55;
}
.backup-opt input {
  width: 15px;
  height: 15px;
  margin: 2px 0 0;
  accent-color: var(--primary);
  flex-shrink: 0;
  cursor: pointer;
}
.backup-opt-text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.backup-opt-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
  line-height: 1.4;
}
.backup-opt-desc {
  font-size: 12px;
  color: var(--text-3);
  line-height: 1.5;
  word-break: break-word;
}
.backup-excl {
  margin-top: 10px;
  padding: 9px 12px;
  border: 1px dashed var(--border);
  border-radius: var(--radius-sm);
}
.backup-excl-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2);
  margin-bottom: 4px;
}
.backup-excl-items {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 14px;
  font-size: 12px;
  color: var(--text-3);
}
.backup-excl-items span {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.backup-excl-items span::before {
  content: '';
  width: 3px;
  height: 3px;
  border-radius: 50%;
  background: var(--text-3);
  opacity: 0.7;
}
.backup-note {
  margin-top: 6px;
}
.backup-secret-note {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  margin-top: 6px;
  color: var(--warn);
  line-height: 1.5;
}
.backup-secret-note :deep(svg) {
  flex-shrink: 0;
  margin-top: 2px;
}
.backup-safety {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
.backup-safety-path {
  min-width: 0;
  word-break: break-all;
}
.backup-safety-reveal {
  padding: 2px 8px;
  font-size: 12px;
  flex-shrink: 0;
}
.backup-actions {
  margin-top: 12px;
}
.backup-none-hint {
  color: var(--danger);
}
.backup-chip {
  margin-right: 6px;
}
.backup-progress-card .card-title {
  font-size: 14px;
}
.backup-spinner {
  display: inline-block;
  width: 12px;
  height: 12px;
  border: 2px solid var(--border);
  border-top-color: #2563eb;
  border-radius: 50%;
  animation: backup-spin 0.9s linear infinite;
  margin-right: 4px;
  vertical-align: -1px;
}
@keyframes backup-spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
