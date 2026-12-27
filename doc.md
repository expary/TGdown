# TGdown 开发文档

本项目的 Telegram 下载、监听和发布共用一个 Rust 服务，管理界面位于 `qiluo_vue/`。维护下载任务时，先按下表找到相应的设计、实现和验收方式。

| 要做的事 | 阅读入口 |
| --- | --- |
| 复核 #21 任务拆分、#29 上传缺块、#93 至 #98 媒体发送 | [八项修复、历史复现和回归入口](docs/TG_DOWNLOAD_ISSUE_REVIEW.md#八项修复与验收) · [SQLite 分段边界和复测数据](docs/TG_DOWNLOAD_ISSUE_REVIEW.md#历史分段和快照共享) |
| 调整下载任务的模块边界、状态、快照或回执 | [下载任务架构与职责拆分](docs/TG_DOWNLOAD_ARCHITECTURE.md) · [迁移、故障测试与回滚](docs/TG_DOWNLOAD_MIGRATION.md) |
| 排查传输、恢复、清理和进度 | [传输约定](docs/TELEGRAM_TRANSFERS.md) · [链路审计与人工恢复](docs/TG_FULL_AUDIT.md) |
| 评估单核、小内存服务器 | [低配部署](docs/TG_LOWMEM.md) · [运行性能与复测记录](docs/TG_RUNTIME_AUDIT.md) |
| 核对机器人同步、会话权限和数据库升级 | [Bot 会话同步与升级](docs/TG_BOT_SYNC.md) |
| 修改下载页、模板、账号或轮询 | [前端启动](qiluo_vue/README.zh-CN.md) · [维护指南](docs/TG_FRONTEND_GUIDE.md) · [请求开销](docs/TG_FRONTEND_EXPERIENCE.md) · [界面验证](docs/TG_FRONTEND_UI_VALIDATION.md) |

## 从请求追到持久化

1. 从 [Vue 请求定义](qiluo_vue/src/api/tgdownload/index.ts) 对照 [Rust 路由](src/api/tg.rs) 和 [请求及响应类型](src/model/tg/args/atg_download.rs)。
2. 从 [下载服务](src/service/tg/stg_download.rs) 区分手动操作与后台任务。后台任务的并发由 [调度器](src/service/tg/download_scheduler.rs) 控制，文件读写由 [传输模块](src/service/tg/transfer.rs) 限流。
3. 对照 [媒体流水线](src/service/tg/media_pipeline.rs) 的发送步骤和 [任务快照](src/model/tg/download_persistence.rs)。查重启问题时从 [启动入口](src/app.rs) 反向核对。

[#21](https://github.com/expary/TGdown/issues/21) 的模块已拆分。状态转换见 [state](src/service/tg/stg_download/state.rs)，八类保存及删除见 [checkpoint](src/service/tg/stg_download/checkpoint.rs)，启动恢复见 [recovery](src/service/tg/stg_download/recovery.rs)。创建、暂停、继续或删除遇到提交错误后，[控制层](src/service/tg/stg_download/checkpoint/control.rs)会核对写库。结果仍不明确时任务暂时停止调度，详见[故障复现与验收](docs/TG_DOWNLOAD_ISSUE_REVIEW.md#控制请求丢失提交结果)。

遇到 `FILE_PART_MISSING`，先按[相册补传记录](docs/TG_DOWNLOAD_ISSUE_REVIEW.md#相册补传期间再次失败)查看成员位置、缺块编号和失败阶段。排查 WebP、WebM、文件名和损坏附件时，对照[发送前预检及回执](docs/TELEGRAM_TRANSFERS.md#视频图片与封面)和[附件测试](src/service/tg/media_pipeline/tests/attachments.rs)。

## 本地开发与构建

在仓库根目录运行。按 [SQLite 部署说明](docs/TG_LOWMEM.md#sqlite-部署) 准备依赖。普通回归和本机后端构建可分别执行以下命令。

~~~sh
cargo test --locked --lib
cargo build --locked --bin qiluo
~~~

原有的跨平台命令保留如下。Linux musl 构建需要配置 `cross` 和相应的容器运行环境。Windows 命令在安装了 MSVC 工具链和目标的 Windows 开发机上执行。

~~~sh
cross build --release --target x86_64-unknown-linux-musl
cargo run --target x86_64-pc-windows-msvc
~~~

涉及下载任务的改动还应按[回归矩阵](docs/TG_DOWNLOAD_MIGRATION.md#回归矩阵)选择对应场景，记录测试所用提交、数据库类型、触发的失败点、恢复后的游标和实际发送次数。
