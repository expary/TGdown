# TGdown 前端

这里是 TGdown 的 Vue 3 管理端。管理账号用来进入控制台；Telegram 账号和机器人在登录后的“账号设置”中配置。真实操作需要同仓库的 Rust API 服务。

## 本地启动

Commitlint 需要 Node.js 22.12 或更高版本。使用 pnpm 8.15.9，在 `qiluo_vue` 目录执行以下命令。已有本地配置时保留原文件。

```bash
pnpm install --frozen-lockfile
cp -n .env.example .env.base.local
pnpm dev
```

访问 [本地登录页](http://127.0.0.1:4000/#/login)。开发服务按 `base` 模式启动，默认把 `/api` 和 `/static` 转发到 `127.0.0.1:5001`。后端地址由 [Vite 配置](vite.config.ts) 的代理目标决定；`VITE_API_BASE_PATH` 设置浏览器使用的请求前缀。所有 `VITE_*` 变量对浏览器公开。

## 常用入口

- **TG 首页**的分析页和工作台在登录后通过 `/tg/account/list`、`/tg/download/tasks`、`/tg/download/templates` 读取本地账号、下载任务和模板。分析页按任务状态每 2～15 秒刷新任务，工作台在有活跃任务时每 15 秒刷新。切到后台时停止轮询。也可以点“刷新全部”更新所有数据。右上角的日月开关可切换明暗主题，刷新后保留选择。
- **账号设置**：应用设置、TG 账号、机器人、代理设置四个分栏，按当前分栏加载。
- **媒体下载**：原搜索框可以匹配任务或账号 ID、账号名称、群组 ID、状态、模板名和当前文件名。“刷新任务”会立即更新任务列表。
- **下载模板**：通过“管理任务模板”进入，编辑下载、过滤、处理和发布规则。已登录时可用 `/#/tg-download/download?template_id=<模板ID>` 预选模板，仍需确认创建任务。
- **侧边栏**只显示当前角色可访问的首页和 TG 下载功能。原系统管理、监控、开发工具和测试入口已移除，旧书签会跳转至当前角色可访问的首页。

菜单取决于当前角色权限。页面缺失时先核对 `/sys/menu/all_router` 返回的路由和组件路径。

## 检查与构建

```bash
pnpm check:tg
pnpm check:table
pnpm check:tg:compile
pnpm ts:check
pnpm lint:check
pnpm build:pro --outDir data/local-check
pnpm check:icons data/local-check
```

模拟回归和隔离编译无需连接 Telegram。开发服务不会自动格式化源码；规范检查独立执行。正式构建读取 `pro` 模式配置，输出目录由 `VITE_OUT_DIR` 指定，默认 `dist`。

最后两条命令使用同一个测试目录。启用离线图标和 CSS 拆分时，`check:icons` 检查登录图标是否随入口加载、实际使用的后台图标是否齐全。不传目录参数时，检查脚本读取 `dist`。

[维护指南](../docs/TG_FRONTEND_GUIDE.md) · [性能与请求对照](../docs/TG_FRONTEND_EXPERIENCE.md) · [验证方法和结果](../docs/TG_FRONTEND_UI_VALIDATION.md) · [历史审查](../docs/TG_FRONTEND_AUDIT.md)
