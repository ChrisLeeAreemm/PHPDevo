<div align="center">

# PHPDevo

**Windows 本地 PHP 开发环境，一站式安装、启动与管理**

[![License: GPLv3](https://img.shields.io/badge/License-GPLv3-16a34a?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011%20x64-2563eb?style=flat-square&logo=windows&logoColor=white)](#系统要求)
[![Release](https://img.shields.io/github/v/release/ChrisLeeAreemm/PHPDevo?style=flat-square&color=f97316&label=release)](https://github.com/ChrisLeeAreemm/PHPDevo/releases/latest)
[![Stars](https://img.shields.io/github/stars/ChrisLeeAreemm/PHPDevo?style=flat-square&color=eab308)](https://github.com/ChrisLeeAreemm/PHPDevo/stargazers)

![Tauri 2](https://img.shields.io/badge/Tauri-2-24C8DB?style=flat-square&logo=tauri&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-2021-000000?style=flat-square&logo=rust&logoColor=white)
![Vue 3](https://img.shields.io/badge/Vue.js-3-4FC08D?style=flat-square&logo=vuedotjs&logoColor=white)
![TypeScript](https://img.shields.io/badge/TypeScript-5-3178C6?style=flat-square&logo=typescript&logoColor=white)
![Vite](https://img.shields.io/badge/Vite-7-646CFF?style=flat-square&logo=vite&logoColor=white)

图形界面一键管理 **Nginx / Apache · PHP 5.6–8.6 · MySQL / MariaDB · Redis · Composer · phpMyAdmin**，支持一键创建 **Laravel / ThinkPHP / Webman** 项目、一键备份与恢复环境与数据库；原生支持 **Webman / Workerman** 项目。

</div>

---

## ✨ 功能一览

| | 功能 | 说明 |
| :---: | --- | --- |
| ⚡ | **一键启停** | 一键启动全部环境，快速切换 Nginx / Apache，支持重载配置与开机自启服务 |
| 🧩 | **运行时管理** | 安装、卸载、离线导入与版本切换，支持多版本 PHP、MySQL 5.7 / 8.4、MariaDB、Redis 等 |
| 🌐 | **站点管理** | PHP / 静态站点统一管理，一键启用 HTTPS（本地根证书一键信任）、切换 PHP 版本与伪静态规则，支持搜索与分组筛选；删除站点/CLI 项目支持可选清理配置与代码目录（代码目录默认保留） |
| 🧙 | **一键创建框架项目** | 三步向导创建 Laravel / ThinkPHP / Webman 项目：自动下载骨架（可选国内镜像源并自动回退）、写入配置、建库与 Laravel 迁移、登记站点或 CLI 项目 |
| 💾 | **一键备份与恢复** | 站点与设置、配置与 HTTPS 证书、数据库 SQL 导出、hosts 快照可勾选打包为 zip；恢复前自动安全备份、失败自动拉起原服务，支持一键回滚 |
| 📦 | **CLI 项目** | Webman / Workerman 项目导入、启停与 Composer 依赖管理；Composer 支持「选择目标项目 / 当前目录执行」双模式，自动定位 `composer.json` 项目根并实时查看输出 |
| 🔄 | **迁移助手** | 从 phpStudy / XAMPP / WampServer / Laragon / 宝塔迁移站点与数据库，支持大库与取消 |
| 🧰 | **扩展与工具** | 常用扩展一键安装、支持 PECL 扩展、phpMyAdmin、自定义下载源与缓存清理 |
| 🔒 | **系统集成** | hosts 自动同步、端口占用诊断、Nginx / Apache / 数据库开机自启、关闭窗口最小化到托盘 |
| 🖥 | **托盘与外观** | 托盘菜单一键启停、应用开机自启动、跟随系统 / 浅色 / 深色主题 |
| 🚀 | **自动更新** | 内置签名校验的应用内更新，检查、下载、安装并重启，保留站点与数据 |

## 📥 下载安装

前往 [**Releases**](https://github.com/ChrisLeeAreemm/PHPDevo/releases/latest) 下载最新版 `PHPDevo_x64-setup.exe`。

- 安装目录不可包含空格或中文，建议如 `D:/PHPDevo`
- 安装与卸载只影响程序文件，站点、数据库与配置保留在数据目录中
- 首次启动会请求管理员权限（用于 hosts、系统服务等），只需确认一次
- **SmartScreen 蓝色提示**：Windows 10/11 下载后首次运行会提示「Windows 已保护你的电脑」。点击「更多信息 → 仍要运行」即可；可对照 Release 说明中的 SHA-256 核对安装包未被篡改。

### 系统要求

- Windows 10 1809+ 或 Windows 11 x64
- Visual C++ 2015–2022 x64 运行库（首次启动会检测并引导安装）
- 下载与迁移功能需要网络连接

## 🔐 数据安全与隐私

- **完全本地运行**：站点、数据库、配置、日志与缓存都保存在你的电脑上，不依赖任何云端账号。
- **不收集数据**：不收集、不上传任何个人信息、站点内容、数据库内容或使用统计，也不需要注册登录。
- **联网范围**：仅在下载或更新软件/运行时/扩展，以及你主动发起的数据库迁移时联网；下载文件会校验完整性，软件更新包会校验数字签名。
- **数据保留**：覆盖安装、升级或卸载程序不会删除数据目录；只有你手动删除目录才会彻底清除数据。
- **本机凭据**：数据库密码等设置仅保存在本机数据目录中，不会随更新或日志发送到外部。

## 📖 文档

- [用户指南](docs/user-guide.md) — 各页面功能与使用说明
- [故障排查](docs/troubleshooting.md) — 常见问题与解决方法
- [GPL-3.0 许可证](LICENSE) — 可自由使用、修改与分发，衍生作品需同样以 GPL-3.0 开源

## 🛠 开发与构建

环境：Windows x64、Rust stable（MSVC）、Node.js 20+、WebView2。

```bash
npm install
npm run typecheck                  # 前端类型检查
npm run build                      # 构建前端
cd src-tauri && cargo test --lib   # 运行 Rust 单元测试

# 签名发布构建（自动更新包需要签名私钥）
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/.tauri/phpdevo.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$(cat ~/.tauri/phpdevo.key.pwd)"
npx tauri build --bundles nsis
```

项目基于 **Tauri 2 + Rust + Vue 3 / TypeScript**；核心源码位于 `src-tauri/`（后端与运行时管理）与 `src/`（桌面界面）。

---

<div align="center">

**[反馈问题](https://github.com/ChrisLeeAreemm/PHPDevo/issues) · [Releases](https://github.com/ChrisLeeAreemm/PHPDevo/releases) · [GPL-3.0 License](LICENSE)**

</div>
