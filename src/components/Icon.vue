<script setup lang="ts">
// 轻量内联 SVG 图标（避免引入图标库）
defineProps<{ name: string; size?: number }>();

const paths: Record<string, string> = {
  dashboard: 'M3 3h8v8H3zM13 3h8v5h-8zM13 10h8v11h-8zM3 13h8v8H3z',
  sites: 'M12 3a9 9 0 100 18 9 9 0 000-18zm0 0c2.5 2.4 4 5.5 4 9s-1.5 6.6-4 9m0-18c-2.5 2.4-4 5.5-4 9s1.5 6.6 4 9M3 12h18',
  projects: 'M4 5h16v14H4zM4 9h16M8 13l2 2-2 2M12 17h4',
  runtimes: 'M12 2l9 5v10l-9 5-9-5V7zM12 12l9-5M12 12v10M12 12L3 7',
  ports: 'M4 7h16v10H4zM8 11h.01M12 11h.01M16 11h.01M8 15h8',
  logs: 'M5 3h11l3 3v15H5zM8 9h8M8 13h8M8 17h5',
  settings: 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z',
  refresh: 'M20 11a8 8 0 10-2.3 5.7M20 5v6h-6',
  external: 'M14 4h6v6M20 4l-9 9M10 6H5v13h13v-5',
  plus: 'M12 5v14M5 12h14',
  trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v6M14 11v6',
  edit: 'M4 20h4L19 9l-4-4L4 16zM14 6l4 4',
  play: 'M6 4l14 8-14 8z',
  stop: 'M6 6h12v12H6z',
  folder: 'M3 6h7l2 2h9v11H3z',
  check: 'M5 12l5 5L20 7',
  close: 'M6 6l12 12M18 6L6 18',
  'chevron-left': 'M15 5l-7 7 7 7',
  'chevron-right': 'M9 5l7 7-7 7',
  warning: 'M12 3l10 18H2zM12 9v5M12 17h.01',
  info: 'M12 3a9 9 0 100 18 9 9 0 000-18zM12 8h.01M11 12h1v5h1',
  upload: 'M12 16V4M7 9l5-5 5 5M4 20h16',
  download: 'M12 4v12M7 11l5 5 5-5M4 20h16',
  terminal: 'M4 5h16v14H4zM8 9l3 3-3 3M13 15h4',
  migrate: 'M4 7h11l-3-3M20 17H9l3 3M15 7l3 3-3 3M9 17l-3-3 3-3',
  tray: 'M4 5h16v10H4zM9 19h6M12 15v4',
  lock: 'M6 11h12v9H6zM8 11V8a4 4 0 018 0v3',
  theme: 'M12 3a9 9 0 109 9 7 7 0 01-9-9z',
  backup: 'M4 7l2-3h12l2 3v11H4zM4 7h16M9 12h6M9 16h6',
  wand: 'M4 20L15 9M13 4l1.2 3.3L17.5 8.5l-3.3 1.2L13 13l-1.2-3.3L8.5 8.5l3.3-1.2zM18.5 14l.8 2.2 2.2.8-2.2.8-.8 2.2-.8-2.2-2.2-.8 2.2-.8z',
};
</script>

<template>
  <svg
    :width="size ?? 16"
    :height="size ?? 16"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.8"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <path :d="paths[name] ?? paths.info" />
  </svg>
</template>
