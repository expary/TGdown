# TGdown

[English](README.md) · [前端操作](qiluo_vue/README.zh-CN.md) · [单核 1 GiB 部署](docs/TG_LOWMEM.md) · [开发文档与下载任务拆分方案](doc.md)

TGdown 使用 Rust 和 Vue 3 管理 Telegram 账号、机器人、媒体下载与发布任务。控制台的分析页和工作台从当前服务读取账号、任务和模板，顶栏可切换明暗主题。管理员登录和 Telegram 登录相互独立。

## 本地运行

准备 Rust、系统 SQLite 开发库、pkg-config、Node.js 22.12 或更高版本，以及 pnpm 8.15.9。上传 JPEG、音频或视频前，请安装 FFmpeg 和 ffprobe 做完整性检查和视频处理。以下命令从仓库根目录执行。

~~~sh
mkdir -p data/web data/static data/upload data/log
cargo build --locked --release --bin qiluo
cd qiluo_vue
pnpm install --frozen-lockfile
cp -n .env.example .env.pro.local
pnpm build:pro
pnpm check:icons dist
cp -a dist/. ../data/web/
cd ..
./target/release/qiluo
~~~

访问 [本地控制台](http://127.0.0.1:5001/)。开发配置会在首次打开空 SQLite 数据库时创建系统表及管理员账号。请在隔离环境中完成首次登录、修改初始密码并设置独立的 JWT 密钥，再开放访问。已有服务保留原来的数据库、签名密钥、会话和媒体目录。升级时无需重新导入 SQL。

## 小配置服务器

建议在相同系统和架构的构建机上生成前后端产物。将二进制、配置和静态文件部署到目标机。按[部署指南](docs/TG_LOWMEM.md)设置数据库和密钥环境变量，低配配置默认监听本机回环地址。可选的 [UPX 打包脚本](scripts/pack-upx.sh)仅创建压缩副本。

通用部门、角色和菜单编辑器、字典、代码生成、邮件、通用定时任务及演示页已移除。保留管理员登录、角色授权、个人资料、服务器指标和 TG 功能。旧数据库中的其他表和授权记录继续保留。

## 测试与维护

~~~sh
cargo test --locked
python3 tests/tg_sqlite_restart.py target/release/qiluo qiluo_vue/dist
~~~

重启测试使用独立的临时数据库。前端检查见[维护指南](docs/TG_FRONTEND_GUIDE.md)。另见[传输与恢复](docs/TELEGRAM_TRANSFERS.md)、[任务复测](docs/TG_FULL_AUDIT.md)和[运行时性能](docs/TG_RUNTIME_AUDIT.md)。

本项目基于 QiLuo，保留[后端许可](LICENSE)与[前端许可](qiluo_vue/LICENSE)。
