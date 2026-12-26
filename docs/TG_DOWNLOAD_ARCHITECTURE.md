# TG 下载任务架构与职责拆分

[开发文档](../doc.md) · [分阶段迁移与验收](TG_DOWNLOAD_MIGRATION.md) · [跟踪 #21](https://github.com/expary/TGdown/issues/21)

**状态为设计提案。** 现状以 [faecaab](https://github.com/expary/TGdown/tree/faecaabdb4498947a649b75a273b150f2a3c2db0) 为基线。下文的目标模块、接口和新增测试用于后续实施。文档提交本身不改变业务行为、数据库或部署方式。

建议在现有 Rust 进程内拆分。先把**谁能改变任务、在哪一步必须写库、写库失败后能否继续**写成可验证的规则。保持外部入口和快照格式，按依赖顺序迁移。已有调度器、传输限额、媒体流水线和数据库适配继续复用。单核实例无需增加服务、队列或数据库连接池。

| 维护问题 | 直接查阅 |
| --- | --- |
| 现有函数往哪里放，哪些代码共享 | [职责与依赖](#职责与依赖) · [函数迁移表](#函数迁移表) |
| 暂停、继续、重启、删除发生竞争 | [任务与记录状态](#任务与记录状态) · [并发与锁顺序](#并发与锁顺序) |
| 回执丢失、重复发布、游标跳过 | [七处保存与失败处理](#七处保存与失败处理) · [扫描与冻结批次](#扫描与冻结批次) · [中断恢复示例](#中断恢复示例) |
| 本地文件不完整、转码失败、上传缺块 | [文件与交付](#文件与交付) · [错误与观测](#错误与观测) |
| 列表、详情、看板数字不一致 | [接口兼容与统计口径](#接口兼容与统计口径) |

## 现状与边界

[下载服务](../src/service/tg/stg_download.rs) 在测试模块前约 2,179 行。一次暂停会经过 HTTP、全局任务表、每任务写锁、快照保存和调度资格判断。发送和游标提交也依赖同一组对象，但写库失败后的处理顺序不同。直接把七处写库调用换成一个无差别的“保存并覆盖内存”函数，会丢失并发下载的结果，或者在回执保存失败时丢掉已经收到的远端消息 ID。

已有三个可复用的边界。

- [DownloadScheduler](../src/service/tg/download_scheduler.rs) 在进程内按任务 ID 去重等待者，用信号量限制同时执行的轮次。能否启动还要核对任务状态。
- [transfer](../src/service/tg/transfer.rs) 管理全局与账号传输额度、运行时字节进度和下载并发。它不决定任务是否完成。
- [media_pipeline::Journal](../src/service/tg/media_pipeline.rs) 定义 `begin` 和 `confirm`。由下载服务实现持久化，流水线负责媒体准备和发送。当前流水线仍反向引用下载服务的两处文件检查，优先消除这一依赖。

## 职责与依赖

以下目录是目标布局。保留 `stg_download.rs` 作为父模块，通过同名目录装载子模块，不同时创建 `stg_download/mod.rs`。每一步只建立当次迁移需要的文件。

~~~text
src/service/tg/
├── stg_download.rs           对外导出与组装
├── stg_download/
│   ├── http.rs               Axum 参数、响应与错误映射
│   ├── commands.rs           创建、暂停、继续、删除
│   ├── queries.rs            列表、详情及只读投影
│   ├── state.rs              转换规则、记录身份、计数与游标候选值
│   ├── registry.rs           任务表、短时访问、写锁与内存索引
│   ├── checkpoint.rs         按操作选择保存与合并顺序
│   ├── recovery.rs           旧快照兼容、索引重建、启动资格
│   ├── runner.rs             轮次编排、定时触发、在途工作收尾
│   ├── scanning.rs           拉取、边界、分组、过滤与扫描结果
│   ├── fetch.rs              手动和任务下载、来源核对与文件落地
│   └── delivery.rs           批次选择、Journal 实现与清理授权
├── media_files.rs            共享的路径、文件名、校验和归属规则
├── download_scheduler.rs     已有的排队去重和并发名额
├── transfer.rs               已有的传输配额和实时进度
├── media_pipeline.rs         已有的媒体准备、分组发布、预览与回执协议
├── account_publish.rs        已有的账号上传与转发
└── bot_api.rs                已有的机器人发送接口
~~~

~~~mermaid
flowchart TD
    API["HTTP / 启动恢复"] --> C["commands / recovery"]
    API --> Q["queries"]
    C --> W["checkpoint"]
    C --> S["download_scheduler"]
    S --> R["runner"]
    R --> F["scanning / fetch"]
    R --> D["delivery"]
    R --> W
    D --> W
    D --> M["media_pipeline"]
    M --> A["account_publish / bot_api"]
    M --> P["media_files"]
    F --> P
    W --> T["state"]
    W --> G["registry"]
    Q --> G
    W --> DB["TgDownloadPersistence"]
~~~

图中箭头表示调用方向。`runner` 作为回调传给调度器，调度器不导入任务状态。媒体流水线只持有 `&impl Journal`，通过接口回调交付层，不导入 `TaskJournal`、全局任务表或 SQL。手动扫描和下载从 HTTP 直接委托 `scanning`、`fetch`，不创建持久任务。图中省略共用的传输限额和只读类型。

- **纯规则**接收借用的数据并返回候选变更或拒绝原因。时钟、配置、扫描结果和存库结果由调用者传入。`state` 不访问全局变量、文件、网络和数据库。
- **运行时**由 `registry` 管理 `running`、每任务写锁、`record_positions`、`next_record_id` 等内存对象。查询方取副本或短期持有 `Arc`，不向调用者返回能跨异步等待的全局锁守卫。
- **持久化**由 `checkpoint` 选择提交策略，[TgDownloadPersistence](../src/model/tg/download_persistence.rs) 保持序列化、读写和事务职责。`recovery` 通过读取接口装载快照，业务模块不自行生成 SQL。
- **副作用**由 `runner` 排序，`fetch` 和 `delivery` 执行。状态转换只产生意图，调用方须取得对应的提交成功结果，才能调度、发送或清理。

## 函数迁移表

| 基线符号 | 目标 | 迁移时需保持的行为 |
| --- | --- | --- |
| `scan`、`download`、`list_tasks`、`task_detail`、`create_task`、`delete_task`、`pause_task`、`resume_task` | `http`，父模块重新导出 | 路由、方法、提取器和响应结构不变 |
| `create_task_impl`、`change_pause`、`delete_task_impl` | `commands` | 创建时解析模板、关键词库与目标，保存本次规则。继续时沿用已冻结规则 |
| `list_tasks`、`task_detail` 内部读取 | `queries` | 锁内取得一致视图，锁外编码。保留列表排序、详情记录顺序和可选进度 |
| `can_start`、`should_schedule_task`、`pause_transition`、`end_snapshot`、`transfer_pending` | `state` | 明确拒绝分支、暂停优先级、游标候选值。把判断和实际写入分开 |
| `DOWNLOAD_TASKS`、`lock_task`、`task_snapshot`、`refresh_current_download` | `registry` | 索引与记录同一时刻更新。当前文件的选择规则可独立测试 |
| `persist_task`、`apply_completion`、各处 `save_state`、`delete_state` | `checkpoint` | 保留每类写入的成功与失败路径，详见下表 |
| `restore_tasks`、`restore_snapshot`、`restore_status`、`reconcile_cover_reply_records` | `recovery` | 先还原回执和状态，再决定调度。保留启动入口 |
| `ensure_task_worker`、`schedule_task`、`run_task_once`、`run_bounded_operations`、`finish_cycle` | `runner` | 只编排一轮。停止接纳新操作后等待在途工作结束 |
| `scan_batch`、`within_scan_window`、`append_scan_group`、`filter_task_group`、`task_order` | `scanning` | 迭代顺序、展示顺序和扫描边界分别处理 |
| `stage_downloads`、`skip_own_forwards`、`merge_batch` | `state`，由执行层调用 | 先校验整批，后修改。冻结动作与网络拉取分离 |
| `download_impl`、`check_download_source`、`download_task_item`、`transfer_media` | `fetch` | 共享下载路径。返回文件结果，由任务执行层合并并保存 |
| `publish_batches`、`publish_pending`、`TaskJournal`、`cleanup_batch` | `delivery` | 保留相册上下文和逐项确认，清理前重新确认持久状态 |
| `verified_source`、`file_complete`、`owned_paths`、`record_path`、`source_file_name`、`bounded_file_name` | `media_files` | 下载与流水线复用相同的命名、校验和归属逻辑，无反向依赖 |

先移动共享叶子函数，再搬调用方。`bounded_file_name` 当前在媒体流水线中，若只搬 `verified_source` 仍会留下反向依赖。其余辅助函数跟随唯一调用者，按需使用 `pub(super)` 或 `pub(in crate::service::tg)`。保持测试夹具 `download_record`、`filter_task` 在 `#[cfg(test)]` 下共享。跨模块读取任务列表的测试仍应穿过公开入口。

### 与任务进度分支对接

另核对了 [feat/task-progress 的 9208aa5](https://github.com/expary/TGdown/tree/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg)。此版本在基线之外，已经做了部分拆分。实施前按目标分支重新检查以下差异。

| 已有实现 | 接入方案 | 额外验收 |
| --- | --- | --- |
| [资源统计与路由](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/api/tg.rs#L49-L52) | 将 `GET /tg/download/tasks/resources` 和 `task_resources` 作为第九个入口保留。`resources.rs` 的缓存属于只读查询，不参与快照提交 | 查询资源总数不应推进游标。区分会话资源数、选中数和确认数 |
| [转发计划](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg/stg_download/forward.rs) 与 `task_chat.rs` | 保留来源解析、转发计划和批次检查。按实际选择的传输路径决定是否需要本地文件 | 直接转发与需要文件的任务分别验证计数和重启，不能用基线的纯转发假设覆盖全部路径 |
| [视频封面](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg/stg_download/video_cover.rs) | 将 `video_cover_path` 与其他路径规则一起共享，下载封面的网络逻辑留在原模块。`media_pipeline/photo.rs` 和 `video.rs` 保留处理职责 | 媒体流水线不再通过下载服务读取路径。验证封面、方向、显示尺寸和旧文件兼容 |
| [相册准备](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg/account_publish/album.rs) 与 `account_publish/upload.rs` | 已有逐个准备、有限缺块修复和分块上传实现。保留准备与最终发送的边界，`Video`、`Posters` 等共享类型若形成反向依赖再提取 | 重复缺块、缩略图与原件分片归属不明时停止。最终发送结果未知时不得重发。对照 [#29](https://github.com/expary/TGdown/issues/29) 单独核对诊断与重启表现 |

### 模块交接时传什么

- **扫描到执行器**传选中项、实际消费边界和停止原因。只有执行器能请求冻结，扫描器拿不到写锁和存库入口。
- **执行器到下载器**传不可变的规则、来源身份、目标路径和暂停检查。返回记录身份、实际文件信息或失败原因，结果不得携带整份可写任务。
- **交付到提交层**传当前任务、批次成员身份、操作阶段与回执。先完整检查映射，再一次合并。不得在发送后重新读取一份旧任务覆盖内存。
- **查询到页面**传同一时点的任务与明细视图。实时传输值单独采样，进度查询本身不得触发调度、写库或清理。

## 任务与记录状态

把执行资格、记录处理进度和远端结果分成三个问题。`task.status` 是对外任务状态，`running` 表示本进程有执行者，`pause_requested` 是要求停下的控制意图。记录的 `status` 只描述文件阶段。是否还需主发布、预览、处理或清理，要结合任务规则和记录回执判断。

| 事件 | 守卫与动作 | 结果 |
| --- | --- | --- |
| 创建 | 规则、账号与目标校验通过，初始快照写入成功 | 注册 `pending`，发起调度 |
| 入场 | 没有执行者、没有暂停请求，且为 `pending` 或开启监听的 `monitoring` | 标记 `running=true` 与状态 `running`。入场本身没有独立的存库步骤 |
| 暂停 | 允许 `pending / running / monitoring / pausing / paused`。先保存暂停请求 | 有执行者时为 `pausing`，否则为 `paused`。已开始的操作仍需结算 |
| 继续 | 无执行者且状态为 `paused` 或 `error`。有不确定发送时先人工核对 | 成功保存 `pending` 和清除暂停请求后才调度。失败保持原状 |
| 正常结束 | 传输、必要交付与文件检查通过，终态保存成功 | 监听进入 `monitoring`，一次性任务进入 `completed` |
| 暂停收尾 | 本轮正常返回且已请求暂停 | 转 `paused`，保留未提交批次。仅监听首次定位有单独规则 |
| 轮次报错 | 下载、交付、文件检查或保存失败 | `error`，不再周期调度。执行错误优先于同轮暂停，保留可恢复信息 |
| 空闲监听 | 已初始化、无新扫描边界、无暂停、无待处理记录或发送 | 恢复 `monitoring`，不写等价快照。任一条件不满足走正常收尾 |
| 删除 | 同一任务写锁内复查无执行者，数据库删除成功 | 再从注册表移除。排队中的执行者复查不到任务即退出 |

**记录转换。** `pending / downloading / failed` 在恢复执行时属于待处理集合。成功下载进入 `downloaded`，已有完整文件进入 `skipped` 并累计去重计数。直接转发在基线中会把匹配项标成 `downloaded`，并未写入本地媒体。后续处理通过 `needs_primary`、`needs_preview`、`needs_processing` 与清理条件判断，不能从单一状态推断交付完成。

**重启顺序。** 先补兼容字段并清除当前文件提示，按记录重建消息位置和下一个记录 ID。旧 `downloading` 有本地路径时基线会恢复为 `downloaded`，否则回到 `pending`。路径有值不能代替文件校验。若启用主发布或预览，且上次为 `running / pausing`、存在发送中标记或已下载项仍需交付，优先恢复为 `error`，要求核对目标。随后才处理暂停意图和纯下载中断。只给可调度状态重新排队，`completed`、`paused` 和 `error` 不自动执行。

## 并发与锁顺序

1. 短暂持有注册表锁，按 `task_id` 取得该任务的写锁引用。立即释放注册表锁，再等待任务写锁。
2. 取得任务写锁后重查任务是否存在、是否仍是同一实例、当前是否允许操作。删除、入场、控制变更和快照提交遵循这一顺序。创建在任务可见前单独保存。
3. 在注册表锁内只做身份校验、取得不可变快照或合并有限字段。释放后才能等待数据库、Telegram、定时器或文件操作。目标实现还要把同步 `metadata`、全历史查找和大批量编码移出全局临界区。
4. 每任务写锁可以覆盖同一任务必要的保存和提交收尾。发送间隔、上传、下载和转码放在写锁外。文件锁按实际下载路径单独管理，结束后再提交结果，避免与任务写锁互相等待。
5. 快照保存期间，正在下载的文件可能已更新进度。控制操作成功时只合并状态、暂停意图和对应错误字段，不能整份换回旧的 `records`。对比同一任务的前后版本，若未来允许异步延迟提交，还需增加版本校验。

`Reservation` 负责排队 ID，调度器的许可负责整轮名额，两者生命周期不同。进入注册表临界区后移交执行资格、释放排队 ID，再检查 `can_start`。已接纳的文件即使遇到另一个文件失败，也要等它们结束并记录结果。禁止提前返回后丢弃其他进行中的操作。

**实现建议。** 将“判断允许的状态变化”和“执行持久化”分开。`checkpoint` 可以用明确命名的方法或穷举枚举表达下表的原因，返回可调度、可发送、已确认或已停止等结果。不要通过多个位置布尔参数控制写入顺序。持锁入口和已持锁内部函数分开，同一个异步调用链不能再次获取同一把任务锁。

## 七处保存与失败处理

下表按操作发生顺序列出基线的七处 `TgDownloadPersistence::save_state` 调用。引用固定版本，后续移动文件不会改变原始证据。这里的“写库失败”包括未收到成功确认，不能据此断言存储端一定没有提交。

| 原调用位置 | 保存前后必须保持的次序 | 写入未确认时 |
| --- | --- | --- |
| [创建 L1537](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L1537) | 初始任务与空记录先入库，再注册和调度 | 不向调度器公开新任务。重新读取确认实际存储状态 |
| [控制 L1624](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L1624) | 从当前状态生成暂停或继续候选，存库后仅合并控制字段 | 返回错误。继续失败不能暴露 `pending` 或发起新调度 |
| [冻结 L2023](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L2023) | 合并选中记录、顺序和 `pending_scan_through`，有需保存的选择或待下载项时先落库 | 不开始本轮传输或发送。保留旧游标。收尾可能另存错误快照 |
| [单项进度 L79](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L79) | 合并下载、去重或失败结果，再按任务锁取得最新快照保存 | 停止接纳新文件，等待已接纳操作。恢复时重验现有文件和身份 |
| [发送前 L587](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L587) | 等发送间隔，重新确认仍可运行，校验整批并标记 `publish_in_progress=true`，存库成功才放行 | 阻止这次发送。内存可能已有标记，不能把它解释为已发送成功 |
| [确认 L603](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L603) | 先验整批映射，再合并处理结果或真实回执、清除发送中标记并保存 | 保留较新的内存证据，停止后续发送或清理。重启按实际存储重新判断 |
| [收尾 L2171](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L2171) | 对成功且未暂停的冻结窗口验文件，生成终态候选，落库后更新内存游标 | 释放运行标记，内存进入 `error`，不采用候选游标。重启从最后可读快照恢复 |

删除调用 `delete_state`，单独检查“数据库失败仍可查询、排队任务无法越过删除”。`Journal::confirm` 也承担仅本地处理、清理前再保存和清理后路径同步。一次调用不一定对应一次 Telegram 发送。

## 扫描与冻结批次

| 字段 | 解释 | 改变条件 |
| --- | --- | --- |
| `last_scanned_message_id` | 已提交扫描边界。`None` 表示未初始化，`Some(0)` 表示已初始化的空会话 | 只有成功的收尾提交可替换运行时的旧边界，另有旧快照的兼容恢复 |
| `pending_scan_through` | 本轮已选记录覆盖到的边界。记录、附件身份和顺序保存在快照中 | 选中待处理记录时冻结，成功提交游标时清除。失败或普通暂停时保留 |
| `record_positions` | 当前任务内从消息 ID 到记录下标的临时索引 | 追加或恢复时重建，不写入快照。使用下标前核对身份 |

- `history` 回溯一次。`both` 先回溯再增量监听。`monitor` 首次只读最新 ID 定位，空会话设为 0。定位已经成功时，即使同轮收到暂停也允许保存定位结果，否则继续时会漏掉暂停期间的新消息。
- 初始回溯从新到旧，使用已扫描最高 ID。增量从已提交 ID 后按旧到新拉取，用实际消费到的最后 ID。`order` 和兼容参数 `reverse` 只影响选中项的排列。用于判断相册结束的下一组首条消息不能计入本轮边界。
- 纯文本或全部被过滤的窗口也可能有新的扫描边界。无选中项不等于没有前进。只有确实无新边界且没有暂停、待传输、待交付或待清理工作时才允许跳过保存。
- 先检查冻结批次，再决定是否联网扫描。有 `pending_scan_through` 时不得用新到达的消息覆盖原选择。恢复时还需处理旧快照中窗口外遗留的失败项。
- 将扫描停止原因显式返回给执行层。建议区分数量满足、已到历史末尾、到达日期边界、预算耗尽、暂停和失败。基线按数量回溯可能在 5,000 条非目标消息后误报完成，见 [#37](https://github.com/expary/TGdown/issues/37)。修复时须证明历史已尽，或提供可继续的位置及明确提示。向更旧历史分页的边界不能复用向前监听的游标。
- 对同会话消息去重时，限定目标会话和回执类型。基线 `skip_own_forwards` 覆盖直接转发。主发布和预览写回来源的情形由 [#23](https://github.com/expary/TGdown/issues/23) 独立处理。仅比较数字 ID 会误伤其他会话中的同号消息。

## 文件与交付

| 任务配置 | 完成本轮的依据 | 本地文件策略 |
| --- | --- | --- |
| `publish_mode=none`，无预览 | 原件通过校验，规则要求的本地加工完成 | 保留原件和要求的副本。副本丢失或损坏的校验缺口见 [#24](https://github.com/expary/TGdown/issues/24) |
| `none` 且 `preview_enabled=true` | 本地条件满足，需预览的视频获得独立预览回执 | 预览不替代原件，不启用主发布后的清理 |
| `forward` | 已登录账号转发，记录与返回的目标 ID 对应。基线禁止同时生成预览 | 无本地下载要求，不能用下载字节衡量完成度 |
| `individual / album` | 按实际发送子批次记录主回执，逐次提交。另有预览时还须完成预览 | 仅清理已授权、已确认、属于本任务的文件 |
| `cover_reply / text_reply` | 分别判断是否需要根消息、封面图、帧和每个回复的回执 | 保留仍需回复的上下文。不能凭一条视频回执虚构封面或根消息 |

### 文件所有权

1. 下载前核对会话、消息、媒体身份、相册、类型与已知大小。照片和文档的 ID 属于不同类型。消息被编辑替换附件时，不得覆盖已冻结的另一份原件。
2. `verified_source` 校验非空普通文件、已知长度和有媒体身份时的预期路径。旧快照可能使用共享路径。`file_complete` 不能证明内容校验和、视频可解码或派生文件正确。
3. 保留普通模式的分块恢复文件和顺序模式独立临时路径。分块写完并同步数据后才记录已完成块。细节见[传输与恢复](TELEGRAM_TRANSFERS.md#下载与恢复)。
4. 派生文件的目标规则是同目录临时写入，成功校验后再替换，失败只移除本次临时文件。重试不能先删上次可用结果。结合 [#30](https://github.com/expary/TGdown/issues/30) 与 [#35](https://github.com/expary/TGdown/issues/35) 验证转码失败和容器兼容。
5. 只有启用清理、主发布模式允许、整组无待发送项且回执再次保存成功时，才逐项核对 `has_cleanup_receipt` 和 `owned_paths`。清理只处理任务专属路径。手动下载、旧版共享文件和归属不明的输出保留。删除完成后另存路径变化。若此时写库失败，再次执行清理需容忍文件已不存在，不能因此重新发送。

### 发送协议

`publish_batches` 在有成员待处理时保留完整相册顺序、文案和已确认成员的上下文。`merge_batch` 先核对整批的 `record_id`、`message_id`、`source_media`、`media_type`、`grouped_id` 及消息唯一性，再修改任何一条记录。远端回执还要在发送适配层核对条数、顺序、正数 ID 和批内唯一性。

~~~mermaid
sequenceDiagram
    participant P as 媒体流水线
    participant J as TaskJournal
    participant DB as 任务快照
    participant TG as Telegram
    P->>J: begin 申请一次发送
    J->>J: 等间隔、复查暂停和批次身份
    J->>DB: 保存发送中标记
    alt 未获准或保存失败
        J-->>P: 停止本次发送
    else 标记已保存
        J-->>P: 允许发送
        P->>TG: 发起本次操作
        alt 收到可核验回执
            TG-->>P: 返回目标消息 ID
            P->>J: confirm 合并至内存
            J->>DB: 保存确认结果
            alt 保存成功
                J-->>P: 允许进入下一步
            else 保存未确认
                J-->>P: 保留证据和文件、停止后续操作
            end
        else 最终发送结果未知
            P->>P: 停止并提示人工核对
        end
    end
~~~

Telegram 发送和本地数据库无法在同一个事务内原子提交。这个协议能阻止已知回执被自动重发，对“远端已收到、本地没拿到回执”仍需核对目标。发送间隔中可以停止。请求已发出后到达的暂停必须等待结果，不能丢弃成功响应。主内容、封面图、封面帧、预览短片和预览帧分别确认，具体字段见 [TgDownloadRecord](../src/model/tg/args/atg_download.rs)。

## 中断恢复示例

假设增量监听已提交到 15，本轮扫描到 25，仅选中消息 16 和 17，使用逐条发布。下表假定在所述步骤之后立即断电，没有额外的错误收尾保存。

| 中断位置 | 最后持久证据 | 恢复决策 |
| --- | --- | --- |
| 冻结前 | 旧游标 15，无本轮选择 | 从 15 后重新扫描。此时本轮不应有任何外部发送 |
| 冻结后，第一项尚未发送 | 旧游标 15，待提交 25，记录为 16 和 17 | 保留选择和顺序。启用发布且快照为运行中时仍按中断规则先核对 |
| 16 已确认，17 的发送前保存明确失败 | 16 有回执 501，17 没有本次获准发送的证据 | 当前调用不得发送 17。保留 501，按最后落库状态恢复 |
| 17 的发送前保存成功，最终响应未知 | 16 有 501，17 有发送中标记 | 重启进入 `error`。先核对主目标及适用的预览目标。确认 17 未送达后才允许手动继续 |
| 17 收到 502，回执写库失败 | 内存曾见 502，重启可能只剩发送中标记 | 停止并保留文件。若目标已有 17，不能直接点继续。核对持久回执与目标后再处理 |
| 两项回执已保存，终态未提交 | 501、502 均可读，旧游标 15，待提交 25 | 经恢复检查后跳过已确认发送，完成剩余校验与收尾，不能因游标旧而重发 |
| 终态成功 | 已提交 25，冻结边界清空 | 后续增量只取 25 之后的消息 |

这里的 501、502 是主目标内的示例消息 ID。若启用了预览，主目标成功不代表预览成功。基线“继续”是恢复执行命令，没有自动补录远端回执的能力。无法确认结果时保持停止，参阅[人工恢复说明](TG_FULL_AUDIT.md#文件保留与手动恢复)。

## 错误与观测

建议在内部保留失败阶段、任务 ID、源消息 ID、成员序号、重试次数、是否发起最终发送和最近成功保存的步骤。外部继续使用原来的错误字段。记录原始原因和建议动作，重启提示不要覆盖唯一诊断。日志省略令牌、会话、完整文案和本地绝对路径。任务、消息 ID 适合排障日志，避免作为监控指标标签。

| 失败阶段 | 处理策略 |
| --- | --- |
| 来源变更、规则无效、文件校验失败 | 保留旧文件和游标，提示修复来源或配置。不能通过扩大重试次数绕过校验 |
| 明确可重试的分块读取失败 | 沿用传输层的次数和退避限制，等待期间检查暂停。不能将下载重试策略套到发布 |
| `messages.uploadMedia` 返回 `FILE_PART_MISSING (value: 962)` | 表示合并上传媒体时缺少编号 962 的分片。单凭此信息无法判定具体文件、网络原因或上传等待时间。记录发生阶段和成员，只有能证明尚未最终发送时才评估有限重试准备步骤，见 [#29](https://github.com/expary/TGdown/issues/29) |
| 最终消息发送超时、回执缺失或错位 | 保留已确认结果、文件与冻结边界，停止自动发送并提示核对。不能推断整个相册都失败 |
| 单个成员准备失败 | 目标行为是仅标记该成员。整组阻断理由记录在任务级，不能把错误写给已确认或未处理成员，见 [#25](https://github.com/expary/TGdown/issues/25) |
| 保存失败或已发送后清理失败 | 区分回执是否持久。未持久先保留文件，已持久仅重做必要的本地步骤 |

## 接口兼容与统计口径

[路由](../src/api/tg.rs) 与 [Vue API](../qiluo_vue/src/api/tgdownload/index.ts) 以 `/tg/download` 为共同前缀。服务器外层前缀沿用部署配置。以下是基线下载服务的八个入口，模板和关键词库有各自的处理器。

| 方法与相对路径 | 处理器 | 兼容点 |
| --- | --- | --- |
| `POST /scan` | `scan` | 只扫描，保留顺序参数与旧别名 |
| `POST /download` | `download` | 手动下载允许单独命名，不能混入任务清理范围 |
| `GET /tasks` | `list_tasks` | 保留 `list` 包装、规则和可选运行时进度 |
| `GET /tasks/detail` | `task_detail` | 查询参数 `task_id`，响应含同一视图下的 `task` 与 `records` |
| `POST /tasks/create` | `create_task` | JSON 请求。按原优先级合并显式参数、模板和默认值 |
| `DELETE /tasks/delete` | `delete_task` | 查询参数 `task_id`，运行中任务拒绝删除 |
| `POST /tasks/pause` | `pause_task` | JSON 请求，区分暂停中与已暂停 |
| `POST /tasks/resume` | `resume_task` | JSON 请求，保存成功才能请求调度 |

保留 [应用启动](../src/app.rs) 使用的 `stg_download::restore_tasks`。任务、账号、会话及分组等大整数 ID 沿用现有 Serde 适配，避免前端经过 `Number` 丢失精度。`message_id` 仍是消息整型字段。旧快照缺字段按原有默认值处理，运行时 `transfer_progress` 不从旧快照恢复。

| 界面要回答的问题 | 使用的数据 | 容易误读的情况 |
| --- | --- | --- |
| 本轮选中了多少项 | 冻结批次中的记录 | `target_count` 会跨轮累计，不能直接当作本轮新增 |
| 有多少文件已就绪 | 本地下载与复用分别看 `downloaded_count`、`deduplicated_count` | 直接转发的 `downloaded_count` 表示已匹配，展示为匹配数 |
| 发出了多少项 | 按模式统计需主发布的记录与对应确认，预览和封面单列 | 一条记录可能有多种回执。不能把 ID 总数或本地下载数直接当作发布完成数 |
| 此刻速度与剩余时间 | [传输进度](TELEGRAM_TRANSFERS.md#进度含义) 的字节、时长和可用总量 | 文件读完仍可能在等确认。总量未知时不推算百分比，轮询失败时标明数据已过期 |

[详情读取](../qiluo_vue/src/views/Tg/Download/useTaskDetail.ts) 要覆盖两次轮询之间重试后又回到同一状态的情况。后续可用可选的明细版本号触发刷新，版本随记录或回执变化，旧服务回退到显式重取。新增摘要或分页要保留旧接口的读取路径。看板不应通过频繁请求每个任务的全部记录取得确认数。

下一步按[迁移与回滚手册](TG_DOWNLOAD_MIGRATION.md)验证现状，再逐步移动代码。
