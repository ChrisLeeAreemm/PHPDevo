<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import Icon from '../components/Icon.vue';
import ToggleSwitch from '../components/ToggleSwitch.vue';
import DeleteSiteModal from '../components/DeleteSiteModal.vue';
import { useAppStore } from '../stores/app';
import { useSitesStore } from '../stores/sites';
import { api } from '../api/ipc';
import {
  PHP_VERSIONS,
  SITE_KIND_LABELS,
  errText,
  siteUrl,
  type PhpVersion,
  type Site,
} from '../types/models';

const app = useAppStore();
const sites = useSitesStore();
const router = useRouter();

const phpVersions = ref<PhpVersion[]>([]);
const switching = ref<Record<string, boolean>>({});
const toggling = ref<Record<string, boolean>>({});
const keyword = ref('');
const groupFilter = ref('__all__');
const deleteTarget = ref<Site | null>(null);

const allGroups = computed(() => {
  const set = new Set<string>();
  for (const s of sites.list) {
    const g = (s.group ?? '').trim();
    if (g) set.add(g);
  }
  return Array.from(set).sort((a, b) => a.localeCompare(b, 'zh-CN'));
});
const ungroupedCount = computed(() => sites.list.filter((s) => !(s.group ?? '').trim()).length);
function groupCount(g: string): number {
  return sites.list.filter((s) => (s.group ?? '').trim() === g).length;
}
watch(allGroups, (gs) => {
  if (!groupFilter.value.startsWith('__') && !gs.includes(groupFilter.value)) {
    groupFilter.value = '__all__';
  }
});
const filteredSites = computed(() => {
  const kw = keyword.value.trim().toLowerCase();
  const gf = groupFilter.value;
  return sites.list.filter((s) => {
    const g = (s.group ?? '').trim();
    if (gf === '__ungrouped__') {
      if (g) return false;
    } else if (gf !== '__all__') {
      if (g !== gf) return false;
    }
    if (!kw) return true;
    const hay = [s.name, s.id, g, s.root, s.php_version ?? '', s.hosts.join(' ')]
      .join('\n')
      .toLowerCase();
    return hay.includes(kw);
  });
});

onMounted(async () => {
  await sites.refresh();
  try {
    phpVersions.value = await api.phpListVersions();
  } catch (e) {
    app.toast('error', '读取 PHP 版本失败', errText(e));
  }
});

const installedVersions = computed(() => {
  const set = new Set(phpVersions.value.filter((p) => p.installed).map((p) => p.version));
  for (const v of PHP_VERSIONS) {
    if (set.has(v)) continue;
  }
  return Array.from(set).sort();
});

function optionsFor(site: Site): string[] {
  const set = new Set(installedVersions.value);
  if (site.php_version) set.add(site.php_version);
  return Array.from(set).sort();
}

function isBuiltin(site: Site): boolean {
  return site.id === 'default' || site.id === '__phpmyadmin';
}

async function changeVersion(site: Site, version: string) {
  if (!version || version === site.php_version) return;
  switching.value[site.id] = true;
  try {
    await sites.setPhpVersion(site.id, version);
  } finally {
    switching.value[site.id] = false;
  }
}

async function toggleEnabled(site: Site, enable: boolean) {
  if (toggling.value[site.id]) return;
  toggling.value[site.id] = true;
  try {
    await sites.setEnabled(site.id, enable);
  } finally {
    delete toggling.value[site.id];
  }
}

function remove(site: Site) {
  if (isBuiltin(site)) return;
  deleteTarget.value = site;
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>管理 PHP 与静态站点；需要常驻运行的 PHP 项目请在「CLI 项目」中管理。</p>
      </div>
      <span class="spacer" />
      <button class="btn" @click="router.push('/composer')"><Icon name="terminal" :size="14" /> Composer</button>
      <button class="btn" @click="router.push('/create?new=1')"><Icon name="wand" :size="14" /> 创建框架项目</button>
      <button class="btn btn-primary" @click="router.push('/sites/new')"><Icon name="plus" :size="14" /> 新建站点</button>
    </div>

    <div v-if="app.hostsPending > 0" class="alert alert-warn">
      <Icon name="warning" :size="16" />
      <div style="flex: 1">
        有 {{ app.hostsPending }} 个域名待同步到 hosts，同步后即可按域名访问站点。
      </div>
      <button class="btn btn-sm btn-primary" @click="app.syncHosts()"><Icon name="upload" :size="13" /> 同步到 hosts</button>
    </div>

    <div class="site-toolbar">
      <input
        v-model="keyword"
        type="text"
        class="site-search"
        placeholder="搜索站点名称、域名、目录或分组…"
        aria-label="搜索站点"
      />
      <div class="log-scopes site-group-filter">
        <button
          type="button"
          class="log-chip"
          :class="{ active: groupFilter === '__all__' }"
          @click="groupFilter = '__all__'"
        >
          全部
          <span class="log-chip-count">{{ sites.list.length }}</span>
        </button>
        <button
          v-if="ungroupedCount > 0"
          type="button"
          class="log-chip"
          :class="{ active: groupFilter === '__ungrouped__' }"
          @click="groupFilter = '__ungrouped__'"
        >
          未分组
          <span class="log-chip-count">{{ ungroupedCount }}</span>
        </button>
        <button
          v-for="g in allGroups"
          :key="g"
          type="button"
          class="log-chip"
          :class="{ active: groupFilter === g }"
          :title="g"
          @click="groupFilter = g"
        >
          {{ g }}
          <span class="log-chip-count">{{ groupCount(g) }}</span>
        </button>
      </div>
    </div>

    <div class="table-wrap">
      <table class="table">
        <thead>
          <tr>
            <th>站点</th>
            <th>类型</th>
            <th>访问地址</th>
            <th>PHP 版本</th>
            <th>访问方式</th>
            <th>状态</th>
            <th>操作</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="s in filteredSites" :key="s.id">
            <td>
              <div class="row" style="gap: 6px">
                <strong>{{ s.name }}</strong>
                <span v-if="s.group" class="badge" :title="`分组：${s.group}`">{{ s.group }}</span>
                <span v-if="isBuiltin(s)" class="badge badge-violet">内置</span>
              </div>
              <div class="tiny muted mono">{{ s.id }}</div>
              <div class="tiny muted break">{{ s.root }}</div>
            </td>
            <td><span class="badge" :class="s.kind === 'php' ? 'badge-blue' : s.kind === 'static' ? '' : 'badge-violet'">{{ SITE_KIND_LABELS[s.kind] }}</span></td>
            <td>
              <a v-if="s.kind === 'php' || s.kind === 'static'" class="mono small" href="#" @click.prevent="sites.openUrl(s.id)">{{ siteUrl(s, app.settings?.engine_https_port ?? 443) }}</a>
              <span v-else class="mono small">{{ siteUrl(s, app.settings?.engine_https_port ?? 443) }}</span>
            </td>
            <td>
              <template v-if="s.kind === 'php'">
                <select
                  class="input-sm"
                  :value="s.php_version ?? ''"
                  :disabled="switching[s.id]"
                  @change="changeVersion(s, ($event.target as HTMLSelectElement).value)"
                >
                  <option v-for="v in optionsFor(s)" :key="v" :value="v">
                    {{ v }}{{ installedVersions.includes(v) ? '' : '（未安装）' }}
                  </option>
                </select>
              </template>
              <span v-else class="muted">-</span>
            </td>
            <td>
              <span v-if="s.address_mode === 'hosts'" class="badge">域名</span>
              <span v-else class="badge badge-amber">端口 {{ s.listen_port }}</span>
              <span v-if="s.https_enabled" class="badge badge-green" style="margin-left: 4px">HTTPS{{ s.force_https ? ' 强制' : '' }}</span>
              <div v-if="s.hosts.length" class="tiny muted break" style="margin-top: 3px">{{ s.hosts.join(', ') }}</div>
            </td>
            <td>
              <div class="site-status-toggle">
                <ToggleSwitch
                  :checked="s.enabled"
                  :loading="!!toggling[s.id]"
                  :title="s.enabled ? '点击停用站点' : '点击启用站点'"
                  @change="toggleEnabled(s, $event)"
                />
                <span class="tiny muted">{{ s.enabled ? '已启用' : '已停用' }}</span>
              </div>
            </td>
            <td>
              <div class="actions">
                <button v-if="s.kind === 'php' || s.kind === 'static'" class="btn btn-sm" title="在默认浏览器打开" @click="sites.openUrl(s.id)">
                  <Icon name="external" :size="13" />
                </button>
                <button class="btn btn-sm" title="运行 Composer" @click="router.push(`/composer?site=${encodeURIComponent(s.id)}`)"><Icon name="terminal" :size="13" /></button>
                <button class="btn btn-sm" @click="router.push(`/sites/${s.id}`)"><Icon name="edit" :size="13" /> 编辑</button>
                <button class="btn btn-sm btn-danger" :disabled="isBuiltin(s)" :title="isBuiltin(s) ? '内置站点不可删除' : '删除站点（可选删除代码目录/数据库）'" @click="remove(s)">
                  <Icon name="trash" :size="13" />
                </button>
              </div>
            </td>
          </tr>
          <tr v-if="sites.list.length === 0">
            <td colspan="7" class="empty">还没有站点，点击右上角「新建站点」开始。</td>
          </tr>
          <tr v-else-if="filteredSites.length === 0">
            <td colspan="7" class="empty">没有匹配的站点，试试调整搜索关键词或分组筛选。</td>
          </tr>
        </tbody>
      </table>
    </div>

    <DeleteSiteModal
      :visible="!!deleteTarget"
      :site="deleteTarget"
      @close="deleteTarget = null"
      @deleted="deleteTarget = null"
    />
  </div>
</template>
