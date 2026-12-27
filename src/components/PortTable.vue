<script setup lang="ts">
import { computed, ref } from 'vue';
import type { PortInfo } from '../types/models';

const props = defineProps<{ ports: PortInfo[]; loading?: boolean }>();

const filter = ref('');
const onlyManaged = ref(false);

const filtered = computed(() => {
  const q = filter.value.trim().toLowerCase();
  return props.ports.filter((p) => {
    if (onlyManaged.value && !p.owner.managed) return false;
    if (!q) return true;
    return (
      String(p.port).includes(q) ||
      p.owner.process_name.toLowerCase().includes(q) ||
      String(p.owner.pid).includes(q) ||
      p.local_addr.toLowerCase().includes(q) ||
      (p.owner.image_path ?? '').toLowerCase().includes(q)
    );
  });
});
</script>

<template>
  <div class="col">
    <div class="row-wrap">
      <input
        v-model="filter"
        type="text"
        placeholder="按端口 / 进程名 / PID / 路径过滤…"
        style="max-width: 320px"
      />
      <label class="checkbox">
        <input v-model="onlyManaged" type="checkbox" /> 仅显示 PHPDevo 管理的进程
      </label>
      <span class="spacer" />
      <span class="small muted">共 {{ filtered.length }} / {{ ports.length }} 条监听</span>
    </div>
    <div class="table-wrap" style="max-height: 58vh">
      <table class="table">
        <thead>
          <tr>
            <th>端口</th>
            <th>协议</th>
            <th>本地地址</th>
            <th>状态</th>
            <th>进程</th>
            <th>PID</th>
            <th>托管</th>
            <th>映像路径</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="p in filtered" :key="`${p.family}-${p.port}-${p.owner.pid}-${p.local_addr}`">
            <td class="mono"><strong>{{ p.port }}</strong></td>
            <td>{{ p.family === 6 ? 'IPv6' : 'IPv4' }}</td>
            <td class="mono small">{{ p.local_addr }}</td>
            <td><span class="badge badge-green">{{ p.state }}</span></td>
            <td>{{ p.owner.process_name }}</td>
            <td class="mono">{{ p.owner.pid }}</td>
            <td>
              <span v-if="p.owner.managed" class="badge badge-blue">PHPDevo</span>
              <span v-else class="badge">外部</span>
            </td>
            <td class="tiny muted break">{{ p.owner.image_path ?? '-' }}</td>
          </tr>
          <tr v-if="filtered.length === 0">
            <td colspan="8" class="empty">
              <span v-if="loading"><span class="spin" /> 正在扫描…</span>
              <span v-else>没有匹配的监听端口</span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>
