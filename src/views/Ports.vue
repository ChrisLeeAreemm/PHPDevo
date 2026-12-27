<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import PortTable from '../components/PortTable.vue';
import Icon from '../components/Icon.vue';
import { api } from '../api/ipc';
import { useAppStore } from '../stores/app';
import { useSitesStore } from '../stores/sites';
import { errText, type PortDiagnosis, type PortInfo } from '../types/models';

const app = useAppStore();
const sites = useSitesStore();

const ports = ref<PortInfo[]>([]);
const loading = ref(false);
const checking = ref(false);
const diagnoses = ref<PortDiagnosis[]>([]);
const checked = ref<string[]>(['engine', 'mysql', 'mariadb', 'redis', 'php']);
const hasChecked = ref(false);

const componentOptions = computed(() => {
  const opts = [
    { value: 'engine', label: `Web 引擎（${app.settings?.engine === 'apache' ? 'Apache' : 'Nginx'} 端口 ${app.settings?.engine_http_port ?? 80}）` },
    { value: 'mysql', label: `MySQL（${app.settings?.mysql_port ?? 3306}）` },
    { value: 'mariadb', label: `MariaDB（${app.settings?.mariadb_port ?? 3307}）` },
    { value: 'redis', label: `Redis（${app.settings?.redis_port ?? 6379}）` },
    { value: 'php', label: '全部 PHP 服务' },
    { value: 'cli', label: '全部 CLI 项目端口' },
  ];
  for (const s of sites.list) {
    if (s.kind === 'webman') {
      opts.push({ value: `cli:${s.id}`, label: `CLI 项目 ${s.name}（${s.cli?.port}）` });
    }
  }
  return opts;
});

async function scan() {
  loading.value = true;
  try {
    ports.value = await api.portsScan();
  } catch (e) {
    app.toast('error', '扫描端口失败', errText(e));
  } finally {
    loading.value = false;
  }
}

async function checkRequired() {
  checking.value = true;
  hasChecked.value = true;
  try {
    diagnoses.value = await api.portsCheckRequired(checked.value);
  } catch (e) {
    app.toast('error', '端口冲突检查失败', errText(e));
  } finally {
    checking.value = false;
  }
}

function toggle(value: string) {
  if (checked.value.includes(value)) checked.value = checked.value.filter((v) => v !== value);
  else checked.value = [...checked.value, value];
}

onMounted(async () => {
  await Promise.all([scan(), sites.refresh()]);
});
</script>

<template>
  <div class="page">
    <div class="page-head">
      <span class="spacer" />
      <button class="btn" :disabled="loading" @click="scan"><Icon name="refresh" :size="14" /> 重新扫描</button>
    </div>

    <div class="card">
      <div class="card-title">
        <Icon name="warning" /> 启动前冲突诊断
        <span class="spacer" />
      </div>
      <div class="row-wrap">
        <label v-for="o in componentOptions" :key="o.value" class="checkbox">
          <input type="checkbox" :checked="checked.includes(o.value)" @change="toggle(o.value)" />
          {{ o.label }}
        </label>
      </div>
      <div class="row" style="margin-top: 12px">
        <button class="btn btn-primary btn-sm" :disabled="checking" @click="checkRequired">
          <span v-if="checking" class="spin" /> 检查所选组件的端口冲突
        </button>
      </div>
      <div v-if="hasChecked" class="col" style="margin-top: 12px">
        <template v-if="diagnoses.length === 0">
          <div class="alert alert-success"><Icon name="check" :size="15" /> 所选组件所需端口均空闲，无冲突。</div>
        </template>
        <div
          v-for="d in diagnoses"
          :key="`${d.component}-${d.port}`"
          class="alert"
          :class="d.kind === 'managed' ? 'alert-info' : 'alert-warn'"
        >
          <Icon name="warning" :size="15" />
          <div>
            <strong>端口 {{ d.port }}（{{ d.component }}）</strong>
            <span v-if="d.kind === 'managed'" class="badge badge-blue">PHPDevo 托管</span>
            <span v-else class="badge badge-amber">外部占用</span>
            <div style="margin-top: 3px">{{ d.message }}</div>
          </div>
        </div>
      </div>
    </div>

    <div class="card">
      <div class="card-title">
        <Icon name="ports" /> 监听端口列表
      </div>
      <PortTable :ports="ports" :loading="loading" />
    </div>
  </div>
</template>
