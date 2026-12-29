import { createRouter, createWebHashHistory } from 'vue-router';

const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: '/', name: 'dashboard', component: () => import('../views/Dashboard.vue'), meta: { title: '概览' } },
    { path: '/sites', name: 'sites', component: () => import('../views/Sites.vue'), meta: { title: '站点' } },
    { path: '/sites/new', name: 'site-new', component: () => import('../views/SiteEdit.vue'), meta: { title: '新建站点' } },
    { path: '/sites/:id', name: 'site-edit', component: () => import('../views/SiteEdit.vue'), meta: { title: '编辑站点' } },
    { path: '/create', name: 'create-project', component: () => import('../views/CreateProject.vue'), meta: { title: '创建项目' } },
    { path: '/projects', name: 'projects', component: () => import('../views/Projects.vue'), meta: { title: 'CLI 项目' } },
    { path: '/runtimes', name: 'runtimes', component: () => import('../views/Runtimes.vue'), meta: { title: '运行时' } },
    { path: '/composer', name: 'composer', component: () => import('../views/Composer.vue'), meta: { title: 'Composer' } },
    { path: '/migrate', name: 'migrate', component: () => import('../views/Migrate.vue'), meta: { title: '迁移' } },
    { path: '/backup', name: 'backup', component: () => import('../views/Backup.vue'), meta: { title: '备份恢复' } },
    { path: '/ports', name: 'ports', component: () => import('../views/Ports.vue'), meta: { title: '端口' } },
    { path: '/logs', name: 'logs', component: () => import('../views/Logs.vue'), meta: { title: '日志' } },
    { path: '/settings', name: 'settings', component: () => import('../views/Settings.vue'), meta: { title: '设置' } },
    { path: '/:pathMatch(.*)*', redirect: '/' },
  ],
});

export default router;
