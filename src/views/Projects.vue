<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import ProjectImportWizard from '../components/ProjectImportWizard.vue';
import DeleteSiteModal from '../components/DeleteSiteModal.vue';
import StatusBadge from '../components/StatusBadge.vue';
import Icon from '../components/Icon.vue';
import { useAppStore } from '../stores/app';
import { useServicesStore } from '../stores/services';
import { useSitesStore } from '../stores/sites';
import {
  cliId,
  procKey,
  SITE_KIND_LABELS,
  siteUrl,
  type ServiceStatus,
  type Site,
} from '../types/models';

const app = useAppStore();
const sites = useSitesStore();
const services = useServicesStore();
const router = useRouter();

const wizardOpen = ref(false);
const busy = ref<Record<string, boolean>>({});
const deleteTarget = ref<Site | null>(null);

onMounted(async () => {
  await Promise.all([sites.refresh(), services.refresh()]);
});

const cliSites = computed(() => sites.cliSites);

function statusOf(site: Site): ServiceStatus {
  const id = cliId(site.id);
  return (
    services.byKey[procKey(id)] ?? {
      id,
      state: 'stopped',
      pid: null,
      exit_code: null,
      started_at: null,
      log_id: `cli.${site.id}`,
      label: `${site.name}（CLI）`,
    }
  );
}

async function start(site: Site) {
  const k = procKey(cliId(site.id));
  busy.value[k] = true;
  try {
    await services.start(cliId(site.id));
  } finally {
    busy.value[k] = false;
  }
}

async function stop(site: Site) {
  const k = procKey(cliId(site.id));
  busy.value[k] = true;
  try {
    await services.stop(cliId(site.id));
  } finally {
    busy.value[k] = false;
  }
}

function remove(site: Site) {
  deleteTarget.value = site;
}

async function onDeleted() {
  deleteTarget.value = null;
  await services.refresh();
}

async function onImported() {
  await Promise.all([sites.refresh(), services.refresh()]);
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <p>导入 PHP 常驻项目并一键启动，通过本机地址访问，无需创建站点。</p>
      </div>
      <span class="spacer" />
      <button class="btn" @click="router.push('/composer')">
        <Icon name="terminal" :size="14" /> Composer
      </button>
      <button class="btn" @click="router.push('/create?framework=webman')">
        <Icon name="wand" :size="14" /> 新建 Webman 项目
      </button>
      <button class="btn btn-primary" @click="wizardOpen = true"><Icon name="plus" :size="14" /> 导入项目</button>
    </div>

    <!-- 运行方式说明（放在列表上方） -->
    <div class="notice-bar">
      <Icon name="info" :size="15" />
      <span>项目的启动、停止由本工具统一管理，停止时会结束它的全部子进程；需要安装依赖时请使用右上角「Composer」。</span>
    </div>

    <div class="table-wrap">
      <table class="table">
        <thead>
          <tr>
            <th>项目</th>
            <th>类型</th>
            <th>运行时</th>
            <th>访问地址</th>
            <th>状态</th>
            <th>操作</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="s in cliSites" :key="s.id">
            <td>
              <div class="row" style="gap: 6px">
                <strong>{{ s.name }}</strong>
                <span class="badge badge-violet">{{ SITE_KIND_LABELS[s.kind] }}</span>
              </div>
              <div class="tiny muted mono">{{ s.id }}</div>
              <div class="tiny muted break">{{ s.root }}</div>
            </td>
            <td>
              <span class="badge badge-violet">CLI 项目</span>
              <div v-if="s.php_version" class="tiny muted" style="margin-top: 3px">PHP {{ s.php_version }}</div>
            </td>
            <td><span class="small">PHP 直接运行</span></td>
            <td>
              <a class="mono small" href="#" @click.prevent="sites.openUrl(s.id)">{{ siteUrl(s, app.settings?.engine_https_port ?? 443) }}</a>
            </td>
            <td>
              <StatusBadge :state="statusOf(s).state" />
              <div v-if="statusOf(s).pid" class="tiny muted mono" style="margin-top: 3px">PID {{ statusOf(s).pid }}</div>
            </td>
            <td>
              <div class="actions">
                <button
                  v-if="statusOf(s).state !== 'running'"
                  class="btn btn-sm btn-primary"
                  :disabled="busy[procKey(cliId(s.id))]"
                  @click="start(s)"
                >
                  <Icon name="play" :size="12" /> 启动
                </button>
                <button v-else class="btn btn-sm" :disabled="busy[procKey(cliId(s.id))]" @click="stop(s)">
                  <Icon name="stop" :size="12" /> 停止
                </button>
                <button class="btn btn-sm" title="在浏览器打开" @click="sites.openUrl(s.id)"><Icon name="external" :size="13" /></button>
                <button class="btn btn-sm" title="运行 Composer" @click="router.push(`/composer?site=${encodeURIComponent(s.id)}`)">
                  <Icon name="terminal" :size="13" />
                </button>
                <button class="btn btn-sm btn-danger" title="删除项目（可选删除代码目录/数据库）" @click="remove(s)">
                  <Icon name="trash" :size="13" />
                </button>
              </div>
            </td>
          </tr>
          <tr v-if="cliSites.length === 0">
            <td colspan="6" class="empty">
              还没有导入项目。点击右上角「导入项目」选择项目目录开始。
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <ProjectImportWizard :visible="wizardOpen" @close="wizardOpen = false" @imported="onImported" />

    <DeleteSiteModal
      :visible="!!deleteTarget"
      :site="deleteTarget"
      @close="deleteTarget = null"
      @deleted="onDeleted"
    />
  </div>
</template>
