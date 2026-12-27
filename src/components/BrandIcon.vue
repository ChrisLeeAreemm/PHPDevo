<script setup lang="ts">
import { computed } from 'vue';
import php from '../assets/brands/php.svg';
import nginx from '../assets/brands/nginx.svg';
import apache from '../assets/brands/apache.svg';
import mysql from '../assets/brands/mysql.svg';
import mariadb from '../assets/brands/mariadb.svg';
import redis from '../assets/brands/redis.svg';
import composer from '../assets/brands/composer.svg';
import phpmyadmin from '../assets/brands/phpmyadmin.svg';
import nssm from '../assets/brands/nssm.svg';
import vcredist from '../assets/brands/vcredist.svg';
import fallback from '../assets/brands/default.svg';

const props = withDefaults(defineProps<{ id: string; size?: number }>(), { size: 18 });

const ICONS: Record<string, string> = {
  php,
  nginx,
  apache,
  mysql,
  mariadb,
  redis,
  composer,
  phpmyadmin,
  nssm,
  vcredist,
};

const src = computed(() => ICONS[props.id] ?? fallback);
</script>

<template>
  <img class="brand-icon" :src="src" :style="{ height: size + 'px' }" :alt="id" draggable="false" />
</template>
