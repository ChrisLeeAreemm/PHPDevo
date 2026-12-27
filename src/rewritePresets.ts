// 站点伪静态预设（实际规则由后端按当前 Web 引擎渲染：Nginx location / 与 Apache Rewrite 规则）。
export interface RewritePreset {
  id: string;
  label: string;
  desc: string;
}

export const REWRITE_PRESETS: RewritePreset[] = [
  { id: 'none', label: '无（默认）', desc: '不设置伪静态，按实际文件访问' },
  { id: 'wordpress', label: 'WordPress', desc: 'WordPress 固定链接伪静态规则' },
  { id: 'laravel', label: 'Laravel', desc: 'Laravel 路由伪静态规则' },
  { id: 'thinkphp', label: 'ThinkPHP', desc: 'ThinkPHP 常用伪静态规则' },
  { id: 'codeigniter', label: 'CodeIgniter', desc: 'CodeIgniter 常用伪静态规则' },
  { id: 'yii2', label: 'Yii2', desc: 'Yii2 美化 URL 伪静态规则' },
  { id: 'custom', label: '自定义', desc: '基于模板自由修改规则内容' },
];

