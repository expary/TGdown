# TG 下载任务架构与职责拆分

[开发文档](../doc.md) · [分阶段迁移与验收](TG_DOWNLOAD_MIGRATION.md) · [拆分复核与故障回归](TG_DOWNLOAD_ISSUE_REVIEW.md) · [跟踪 #21](https://github.com/expary/TGdown/issues/21)

**本分支已完成 #21 的模块拆分。** [faecaab](https://github.com/expary/TGdown/tree/faecaabdb4498947a649b75a273b150f2a3c2db0) 用于追溯原有写入位置。当前实现以[下载入口](../src/service/tg/stg_download.rs)、[模块目录](../src/service/tg/stg_download/)和[回归测试](../src/service/tg/stg_download/tests/)为准。

下载任务仍在原 Rust 进程执行，共用调度器、传输限额、媒体流水线和数据库连接池。审查改动时先确认**谁能改变任务、在哪一步必须写库、写库失败后能否继续**。结构拆分保留原 HTTP 和快照约定。

| 维护问题 | 直接查阅 |
| --- | --- |
| 现有函数往哪里放，哪些代码共享 | [职责与依赖](#职责与依赖) · [函数迁移表](#函数迁移表) |
| 暂停、继续、重启、删除发生竞争 | [任务与记录状态](#任务与记录状态) · [并发与锁顺序](#并发与锁顺序) |
| 回执丢失、重复发布、游标跳过 | [保存与失败处理](#保存与失败处理) · [扫描与冻结批次](#扫描与冻结批次) · [中断恢复示例](#中断恢复示例) |
| 本地文件不完整、转码失败、上传缺块 | [文件与交付](#文件与交付) · [错误与观测](#错误与观测) |
| 列表、详情、看板数字不一致 | [接口兼容与统计口径](#接口兼容与统计口径) |

## 模板如何在已有任务上生效

- [模板同步](../src/service/tg/stg_download/template_sync.rs) 通过 `template_id` 关联任务。创建时在 `BINDINGS` 读锁下核对版本并注册，保存模板或引用的词库时在写锁下生成待应用的有效版本。释放该锁后才逐个提交任务，避免在全局锁下读取任务历史。
- 已在执行、存在冻结批次或未完成首次回溯时，先按原规则完成这一批。连续编辑只保留最新候选。保存后的数量、顺序和过滤规则用于后续工作，已经提交的游标不会回退。已完成的历史任务开启监听后从原游标继续。暂停与错误状态保留。
- [提交模板变更](../src/service/tg/stg_download/checkpoint/template.rs) 持有单任务写锁。`template_revision` 记录已应用版本。`template_history` 按游标区间记住当时的发布模式、预览开关及目标。新规则不能追溯要求旧消息补发、重做预览或清理本地文件。
- 列表与详情用 `template_update.message` 提示同步进度。`blocked` 为真时检查发送身份、目标、原任务回执和存储状态。缺少所需机器人或目标时停止调度，保留原任务，保存兼容的模板后重新核对。保存失败会自动重试，收到成功确认或读回相同快照后才能切换。
- 启动时按已绑定的模板编号核对有效版本，覆盖停机期间的变更。旧快照没有版本时比较实际规则。模板已删除则沿用上次成功应用的规则。模板不可读时阻止新调度并提示排查。

## 任务创建与模板确认

1. `GET /tg/download/templates` 将可解析的模板放入 `list`。`invalid` 单独列出损坏记录的 ID、名称和原因。修复前保留原始规则，不能把损坏记录当成默认模板执行。如果只是词库失效，模板仍可编辑，`unavailable_reason` 说明需要修复的引用。保存模板与删除词库在事务内锁定同一词库行，运行中的批次继续使用已冻结的关键词。
2. 指定 `template_id` 的客户端必须把所选条目的 `revision` 原样传入 `template_revision`。版本覆盖模板字段和引用词库内容。后端按同一份规则校验并构造任务，版本缺失或不匹配时返回冲突，拒绝落库和调度。升级时同步更新前端和 API 客户端。发生冲突时重新加载模板并请操作者核对用途、账号、预览目标、清理规则与词库，禁止自动重试。未选模板时两个字段都省略，默认只下载。选用模板时，创建弹窗仅填写来源和所需的发送身份、目标，不提交 `limit`、`order`、`reverse`、`monitor` 或 `upload_mode`。后端优先采用模板中的数量、顺序、监听方式和上传方式。回溯与顺序只在模板编辑页的“消息范围”设置。
3. 只发预览且模板已指定个人账号时，该账号同时用于创建校验、任务快照、目标资源查询和预览发送。主发布与预览可以分别使用两个账号。机器人模式中的模板账号仅用于查询选群，发送使用选定的机器人。刷新同一个机器人的候选会话时只保留 ID 和类型仍匹配的选择，首次选择、更换机器人、目标失效或读取失败时需重新指定。
4. 账号列表每页 100 条，机器人会话每页 200 条，按数据库返回的总数读到末页后再过滤目标。个人账号与机器人独立加载。只为当前来源群请求头像，按账号、群类型、群 ID 和照片版本缓存至多 6 张，关闭弹窗后释放。删除任务需再次确认任务 ID，删除记录与回执会保留本地媒体文件。

编辑器显示视频封装、转码参数及静态图片格式、缩放和 JPEG 质量。仅修改备注会保留处理方式，切回保留原件后停止对应转换。保存期间如有新输入，保留草稿并提示再次保存，新建模板会复用首次成功返回的 ID。

## 现状与边界

基线下载服务在测试模块前约 2,179 行。现在父模块只声明子模块、重新导出九个 HTTP 入口和启动恢复入口。一次暂停会经过 HTTP、全局任务表、每任务写锁、快照保存和调度资格判断。发送和游标提交也依赖同一组对象，但写库失败后的处理顺序不同。直接把七处写库调用换成一个无差别的“保存并覆盖内存”函数，会丢失并发下载的结果，或者在回执保存失败时丢掉已经收到的远端消息 ID。

已有三个可复用的边界。

- [DownloadScheduler](../src/service/tg/download_scheduler.rs) 在进程内按任务 ID 去重等待者，用信号量限制同时执行的轮次。能否启动还要核对任务状态。
- [transfer](../src/service/tg/transfer.rs) 管理全局与账号传输额度、运行时字节进度和下载并发。它不决定任务是否完成。
- [media_pipeline::Journal](../src/service/tg/media_pipeline.rs) 定义 `begin` 和 `confirm`。由下载服务实现持久化，流水线负责媒体准备和发送。两侧共享 [media_files](../src/service/tg/media_files.rs)。流水线的生产代码不再依赖下载服务。

## 职责与依赖

下图列出生产模块。各文件只向调用方公开所需接口。测试夹具见 [test_fixtures.rs](../src/service/tg/test_fixtures.rs)。

~~~text
src/service/tg/
├── stg_download.rs           对外导出与组装
├── stg_download/
│   ├── http.rs               Axum 参数、响应与错误映射
│   ├── commands.rs           创建、暂停、继续、删除
│   ├── queries.rs            列表、详情及只读投影
│   ├── queries/
│   │   ├── download_page.rs  任务卡片分页、跨页选中与筛选
│   │   └── detail_page.rs    消息、相册、回复分页与全任务统计
│   ├── resources.rs          会话统计、缓存和不可用状态
│   ├── state.rs              启动、暂停、继续、收尾与游标候选值
│   ├── archive.rs            判断停止状态能否释放历史，核对恢复时的快照指纹
│   ├── records.rs            冻结、身份核验、回执合并、下载计数和活跃集合
│   ├── source.rs             会话、附件身份和监听目标校验
│   ├── registry.rs           任务表、短时访问、写锁与内存索引
│   ├── template_sync.rs      对照有效模板、等待批次完成、保留历史发布规则
│   ├── checkpoint.rs         按操作选择保存与合并顺序
│   ├── checkpoint/control.rs   创建、暂停、继续、删除及结果核对
│   ├── checkpoint/template.rs  核对存储结果后应用模板并按需恢复归档
│   ├── recovery.rs           旧快照兼容、索引重建、启动资格
│   ├── runner.rs             轮次编排、定时触发、在途工作收尾
│   ├── scanning.rs           拉取、边界、分组、过滤与扫描结果
│   ├── fetch.rs              手动和任务下载、来源核对与文件落地
│   ├── forward.rs            伴随批次保存的转发路径选择及检查
│   ├── video_cover.rs        来源视频的封面下载
│   └── delivery.rs           批次选择、Journal 实现与清理授权
├── media_files.rs            共享的路径、文件名、校验和归属规则
├── download_scheduler.rs     已有的排队去重和并发名额
├── transfer.rs               已有的传输配额和实时进度
├── formatted_text.rs         Telegram 文案实体的读取、校验与账号发送转换
├── media_pipeline/captions.rs    模板展开、标题选择和文案过滤
├── media_pipeline/captions/edits.rs  替换和删除后重算 UTF-16 范围
├── media_pipeline.rs         媒体准备、分组发布、预览与回执协议
├── media_pipeline/cover_replies.rs  主封面、视频与保留原图的回复分组
├── media_pipeline/previews.rs   预览相册、截图分配和断点恢复
├── media_pipeline/integrity.rs  上传前检查文件结构、摘要、音视频解码结果
├── account_publish.rs        已有的账号上传与转发
└── bot_api.rs                已有的机器人发送接口
~~~

~~~mermaid
flowchart TD
    API["HTTP / 启动恢复"] --> C["commands / recovery"]
    API --> Q["queries"]
    C --> W["checkpoint"]
    C --> R["runner"]
    R --> S["download_scheduler"]
    S -.调度回调.-> R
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
    Q --> U["resources"]
    W --> V["records"]
    T --> V
    W --> DB["TgDownloadPersistence"]
~~~

图中箭头表示调用方向。`runner` 作为回调传给调度器，调度器不导入任务状态。媒体流水线只持有 `&impl Journal`，通过接口回调交付层，不导入 `TaskJournal`、全局任务表或 SQL。手动扫描和下载从 HTTP 直接委托 `scanning`、`fetch`，不创建持久任务。图中省略共用的传输限额和只读类型。

- **纯规则**接收借用的数据并返回候选变更或拒绝原因。时钟、配置、扫描结果和存库结果由调用者传入。`state` 不访问全局变量、文件、网络和数据库。
- **运行时**由 `registry` 管理 `running`、每任务写锁、`record_positions`、`next_record_id` 等内存对象。查询方取副本或短期持有 `Arc`，不向调用者返回能跨异步等待的全局锁守卫。
- **持久化**由 `checkpoint` 选择提交策略，[TgDownloadPersistence](../src/model/tg/download_persistence.rs) 保持序列化、读写和事务职责。`recovery` 通过读取接口装载快照，业务模块不自行生成 SQL。
- **副作用**由 `runner` 排序，`fetch` 和 `delivery` 执行。状态转换只产生意图，调用方须取得对应的提交成功结果，才能调度、发送或清理。

## 函数迁移表

| 符号或职责 | 所属模块 | 行为约定 |
| --- | --- | --- |
| `scan`、`download`、`task_list`、`task_detail`、`task_resources`、`create_task`、`delete_task`、`pause_task`、`resume_task` | `http`，父模块重新导出 | 路由、方法、提取器和响应结构不变 |
| `create`、`pause`、`resume`、`delete` | `commands` | 创建时解析模板、关键词库与目标，保存本次规则。继续时沿用已冻结规则 |
| `list_tasks`、`summary`、`detail`、`resource_overview` | `queries` | 锁内取得一致视图，锁外编码。保留列表排序、详情记录顺序和可选进度 |
| `can_start`、`should_schedule_task`、`pause_transition`、`end_snapshot`、`apply_completion` | `state` | 明确拒绝分支、暂停优先级、游标候选值。把判断和实际写入分开 |
| `TASKS`、`lock_task`、`TaskWrite`、`task_snapshot` | `registry` | 索引与记录同一时刻更新。当前文件的选择规则可独立测试 |
| `Checkpoints`、`SnapshotStore`、`Write`、`delete` | `checkpoint` | 保留每类写入的成功与失败路径，详见下表 |
| `restore_tasks`、`restore_snapshot`、`restore_status`、`reconcile_cover_reply_records` | `recovery` | 先还原回执和状态，再决定调度。保留启动入口 |
| `ensure_task_worker`、`schedule_task`、`run_task_once`、`run_cycle` | `runner` | 只编排一轮。停止接纳新操作后等待在途工作结束 |
| `scan_batch`、`within_scan_window`、`append_scan_group`、`filter_task_group`、`task_order` | `scanning` | 迭代顺序、展示顺序和扫描边界分别处理 |
| `stage_page_at`、`skip_own_forwards`、`merge_batch`、`transfer_pending` | `records` | 先校验整批，后修改。冻结动作与网络拉取分离 |
| `download_impl`、`download_positions`、`run_bounded_operations` | `fetch` | 共享下载路径。返回文件结果，由任务执行层合并并保存 |
| `publish_batches`、`publish_pending`、`TaskJournal`、`cleanup_batch` | `delivery` | 保留相册上下文和逐项确认，清理前重新确认持久状态 |
| `verified_source`、`file_complete`、`owned_paths`、`record_path`、`source_file_name`、`bounded_file_name` | `media_files` | 下载与流水线复用相同的命名、校验和归属逻辑，无反向依赖 |

`bounded_file_name` 和 `verified_source` 一起放在共享模块。`download_record`、`filter_task` 只供 `#[cfg(test)]` 使用。媒体流水线的跨模块测试可经公开入口检查任务列表响应。

### 与任务进度分支对接

[feat/task-progress 的 9208aa5](https://github.com/expary/TGdown/tree/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg) 已增加下列入口和功能。当前分支一并保留。

| 已有实现 | 接入方案 | 额外验收 |
| --- | --- | --- |
| [资源统计与路由](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/api/tg.rs#L49-L52) | 将 `GET /tg/download/tasks/resources` 和 `task_resources` 作为第九个入口保留。`resources.rs` 的缓存属于只读查询，不参与快照提交 | 查询资源总数不应推进游标。区分会话资源数、选中数和确认数 |
| [转发计划](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg/stg_download/forward.rs) 与 `task_chat.rs` | 保留来源解析、转发计划和批次检查。按实际选择的传输路径决定是否需要本地文件 | 直接转发与需要文件的任务分别验证计数和重启，不能用基线的纯转发假设覆盖全部路径 |
| [视频封面](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg/stg_download/video_cover.rs) | 将 `video_cover_path` 与其他路径规则一起共享，下载封面的网络逻辑留在原模块。`media_pipeline/photo.rs` 和 `video.rs` 保留处理职责 | 媒体流水线不再通过下载服务读取路径。验证封面、方向、显示尺寸和旧文件兼容 |
| [相册准备](https://github.com/expary/TGdown/blob/9208aa5cb92d1678e5f829c5d9fac6d77f244496/src/service/tg/account_publish/album.rs) 与 `account_publish/upload.rs` | 已有逐个准备、有限缺块修复和分块上传实现。保留准备与最终发送的边界，`Video`、`Posters` 等共享类型若形成反向依赖再提取 | 重复缺块、缩略图与原件分片归属不明时停止。最终发送结果未知时不得重发。对照 [#29](https://github.com/expary/TGdown/issues/29) 单独核对诊断与重启表现 |

### 模块交接时传什么

- **扫描到执行器**传 `ScanPage { items, through, before }`。`state::admit` 将运行轮次的暂停信号交给扫描器，手动扫描不关联后台任务。只有执行器能请求冻结，扫描器拿不到写锁和存库入口。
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

**停止任务的历史。** 已完成的一次性任务和无未决批次的暂停、失败监听任务可在保存成功或启动回读后释放记录及位置索引。摘要保留任务、原错误、游标、视图版本、记录数、回执统计及指纹。指纹覆盖完整持久化元数据和按顺序排列的所有分组内容，不随进程外的修改自动更新。详情和手动继续在同一个任务写锁内校验指纹。继续还需重建索引、通过回执和目标检查并保存 `pending`，随后才将记录装回原注册项。不可把摘要中的空历史持久化。删除和继续复用同一写锁，排队的详情读到版本变更时要求刷新。

**重启顺序。** [存储读取层](../src/model/tg/download_persistence/load.rs) 按任务 ID 每页取 64 个键，逐个读取同一事务中的头和分组。每个快照独立校验，单个坏行不会阻断下一页。先补兼容字段并清除当前文件提示。可恢复任务按记录重建消息位置和下一个记录 ID。旧 `downloading` 有本地路径时基线会恢复为 `downloaded`，否则回到 `pending`。路径有值不能代替文件校验。若启用主发布或预览，且上次为 `running / pausing`、存在发送中标记或已下载项仍需交付，优先恢复为 `error`，要求核对目标。随后才处理暂停意图和纯下载中断。只给可调度状态重新排队，`completed`、`paused` 和 `error` 不自动执行。

### 已完成历史

已完成的一次性任务，以及通过 [stopped_monitor](../src/service/tg/stg_download/archive.rs) 检查的暂停或失败监听任务，可以释放明细和消息位置索引。仍在监听、存在冻结窗口、回溯页、待下载项或未决发送的任务保留明细。保存失败时也必须保留内存中的记录。`writable_snapshot` 拒绝把摘要覆盖到持久化历史。

列表、分析页和工作台可以直接使用摘要。查询已释放的明细时，先取任务写锁，复查版本和摘要，再在注册表锁外按 ID 读库，校验原始快照后做格式兼容。读取异常时返回错误。常驻明细通过共享快照读取。两条路径都在读取后按需分页，已归档任务仍需读回并校验整份历史。

## 并发与锁顺序

1. 短暂持有注册表锁，按 `task_id` 取得该任务的写锁引用。立即释放注册表锁，再等待任务写锁。
2. 取得任务写锁后重查任务是否存在、是否仍是同一实例、当前是否允许操作。删除、入场、控制变更和快照提交遵循这一顺序。创建在任务可见前单独保存。
3. 在注册表锁内只做身份校验、取得不可变快照或合并有限字段。释放后才能等待数据库、Telegram、定时器或文件操作。终态文件校验通过 `spawn_blocking` 在锁外执行。当前文件由活跃位置集合维护。任务 ID 被删除再注册时，通过写锁实例身份排除旧等待者。
4. 每任务写锁可以覆盖同一任务必要的保存和提交收尾。发送间隔、上传、下载和转码放在写锁外。文件锁按实际下载路径单独管理，结束后再提交结果，避免与任务写锁互相等待。
5. [记录历史](../src/model/tg/record_history.rs) 在接口和磁盘上仍是扁平 JSON 数组。内存按 128 条共享不可变块。与详情或保存快照重叠时，首次写入只复制块指针和被编辑的块，跨块反转历史也走相同的写入口。每块最多保存四个 SQLite 组摘要，修改前失效。摘要只描述 JSON 内容，写入时必须重新核对数据库。
6. 快照保存期间，正在下载的文件可能已更新进度。控制操作成功时只合并状态、暂停意图和对应错误字段，不能整份换回旧的 `records`。对比同一任务的前后版本，若未来允许异步延迟提交，还需增加版本校验。

`Reservation` 负责排队 ID，调度器的许可负责整轮名额，两者生命周期不同。进入注册表临界区后移交执行资格、释放排队 ID，再检查 `can_start`。已接纳的文件即使遇到另一个文件失败，也要等它们结束并记录结果。禁止提前返回后丢弃其他进行中的操作。

[任务写锁](../src/service/tg/stg_download/registry.rs) 用 `TaskWrite` 保持单任务串行顺序。[提交层](../src/service/tg/stg_download/checkpoint.rs) 的 `Checkpoints<S>` 调用 `SnapshotStore`。生产适配器统一调用 `save_state` 和 `delete_state`，注入故障的测试替身使用完全相同的调用顺序。持有任务写锁期间不得递归获取同一把锁。

## 保存与失败处理

基线有七处 `TgDownloadPersistence::save_state` 调用。当前提交层增加了 `Template`，共八类保存。引用固定版本，后续移动文件不会改变原始证据。这里的“写库失败”包括未收到成功确认，不能据此断言存储端一定没有提交。

**控制请求丢失响应**　[控制提交层](../src/service/tg/stg_download/checkpoint/control.rs)经写库核对同一实例和完整快照。核对期间只保留本任务的写锁。HTTP 请求中断后，已开始的控制操作继续执行。若回读失败或数据矛盾，内存中的 `pending_control` 阻止入场、冻结、后续写入与模板切换。列表和详情展示 `error` 与核对原因。调度轮询和下一次控制请求可再次核对。进程重启从实际持久数据恢复，旧快照无需增加控制字段。详见 [#21 故障注入](TG_DOWNLOAD_ISSUE_REVIEW.md#控制请求丢失提交结果)。

| 原调用位置 | 保存前后必须保持的次序 | 写入未确认时 |
| --- | --- | --- |
| `Create` [创建 L1537](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L1537) | 初始任务与空记录先入库，再注册和调度 | 候选完全一致才允许调度。无法回读时登记为待核对，同进程内重试相同参数可定位该创建 |
| `Template` [模板切换](../src/service/tg/stg_download/checkpoint/template.rs) | 完成冻结批次，核对原回执与目标，保存候选快照后再更新内存和调度 | 回读并比较完整快照指纹。无法确认时保留旧状态和待处理版本，暂停新调度 |
| `Control` [控制 L1624](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L1624) | 从当前状态生成暂停或继续候选，存库后仅合并控制字段 | 回读确认后才采用候选。未生效则维持旧状态。结果不明时不能调度，并保留期间到达的回执 |
| `Freeze` [冻结 L2023](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L2023) | 合并选中记录、顺序和 `pending_scan_through`，有需保存的选择或待下载项时先落库 | 不开始本轮传输或发送。保留旧游标。收尾可能另存错误快照 |
| `Progress` [单项进度 L79](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L79) | 合并下载、去重或失败结果，再按任务锁取得最新快照保存 | 停止接纳新文件，等待已接纳操作。恢复时重验现有文件和身份 |
| `BeforeSend` [发送前 L587](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L587) | 等发送间隔，重新确认仍可运行，校验整批，仅给本次将发出的成员标记 `publish_in_progress=true`，存库成功才放行 | 阻止发送并恢复内存中的原批次，保留旧的未决标志。若数据库已提交但响应丢失，重启以实际快照为准 |
| `Confirm` [确认 L603](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L603) | 先验整批映射，再合并处理结果或真实回执、清除发送中标记并保存 | 保留较新的内存证据，停止后续发送或清理。重启按实际存储重新判断 |
| `Finish` [收尾 L2171](https://github.com/expary/TGdown/blob/faecaabdb4498947a649b75a273b150f2a3c2db0/src/service/tg/stg_download.rs#L2171) | 对成功且未暂停的冻结窗口验文件，生成终态候选，落库后更新内存游标 | 释放运行标记，内存进入 `error`，不采用候选游标。重启从最后可读快照恢复 |

删除调用 `delete_state`。若调用失败，只有明确查无该任务才能确认删除，原任务仍存在时保留记录。注册表移除旧实例后，原写锁的等待者不能再入场或改写同编号新实例。`Journal::confirm` 也承担仅本地处理、清理前再保存和清理后路径同步。一次调用不一定对应一次 Telegram 发送。

## 扫描与冻结批次

| 字段 | 解释 | 改变条件 |
| --- | --- | --- |
| `last_scanned_message_id` | 已提交扫描边界。`None` 表示未初始化，`Some(0)` 表示已初始化的空会话 | 只有成功的收尾提交可替换运行时的旧边界，另有旧快照的兼容恢复 |
| `pending_scan_through` | 本轮已选记录覆盖到的边界。记录、附件身份和顺序保存在快照中 | 选中待处理记录时冻结，成功提交游标时清除。失败或普通暂停时保留 |
| `history_scan` | 数量回溯时保存 `before`、`newest`、`selected`，分别表示下一页的排他上界、已读最高 ID 和选中数 | 中间页收尾保存为 `pending` 或 `paused`，完成选择才改用冻结批次。不得与两个扫描边界同时存在 |
| `record_positions` | 当前任务内从消息 ID 到记录下标的临时索引 | 追加或恢复时重建，不写入快照。使用下标前核对身份 |

- `history` 回溯一次。`both` 先回溯再增量监听。`monitor` 首次只读最新 ID 定位，空会话设为 0。定位已经成功时，即使同轮收到暂停也允许保存定位结果，否则继续时会漏掉暂停期间的新消息。
- 初始回溯从新到旧，使用已扫描最高 ID。增量从已提交 ID 后按旧到新拉取，用实际消费到的最后 ID。`order` 和兼容参数 `reverse` 只影响选中项的排列。用于判断相册结束的下一组首条消息不能计入本轮边界。
- 纯文本或全部被过滤的窗口也可能有新的扫描边界。无选中项不等于没有前进。只有确实无新边界且没有暂停、待传输、待交付或待清理工作时才允许跳过保存。
- 先检查冻结批次，再决定是否联网扫描。有 `pending_scan_through` 时不得用新到达的消息覆盖原选择。恢复时还需处理旧快照中窗口外遗留的失败项。
- [#37](https://github.com/expary/TGdown/issues/37) 的按数量回溯每页最多扫描 5,000 条，另有相册边界预读。未达到数量且无法证明历史耗尽时，先持久化 `history_scan` 再释放执行名额。部分页不下载、不发布、不前移监听游标。下次入场从更旧的位置继续。
- [#23](https://github.com/expary/TGdown/issues/23) 的监听任务在创建、恢复和冻结前检查来源与目标。主发布或预览不能写回来源。转发仅在目标和来源是同一会话时按已确认的回执排除自己发出的消息。

## 文件与交付

| 任务配置 | 完成本轮的依据 | 本地文件策略 |
| --- | --- | --- |
| `publish_mode=none`，无预览 | 原件通过校验，规则要求的本地加工完成 | 保留原件和要求的副本。副本校验见 [#24](https://github.com/expary/TGdown/issues/24) |
| `none` 且 `preview_enabled=true` | 本地条件满足，需预览的视频获得独立预览回执 | 预览不替代原件，不启用主发布后的清理 |
| `forward` | 按已冻结的 `forward_via_upload` 选择交付路径，记录与目标 ID 逐项对应 | 直接转发无需本地媒体，走上传的记录需验证对应文件。以实际回执统计完成量 |
| `individual / album` | 按实际发送子批次记录主回执，逐次提交。另有预览时还须完成预览 | 仅清理已授权、已确认、属于本任务的文件 |
| `cover_reply / text_reply` | 分别判断是否需要根消息、封面图、帧和每个回复的回执 | 保留仍需回复的上下文。不能凭一条视频回执虚构封面或根消息 |

### 封面与图片回复

[封面模块](../src/service/tg/media_pipeline/cover_replies.rs)负责选图、生成封面、发送标题和保存根消息回执。两条上传路径使用相同的选择结果。[封面设置弹窗](../qiluo_vue/src/views/Tg/DownloadTemplates/components/CoverOptions.vue)维护独立草稿。两个入口都只写模板字段，创建任务时无需另选。操作示例见[封面和原图回复](TELEGRAM_TRANSFERS.md#封面和原图回复)。

文案按原文和 `caption_entities` 一起冻结。偏移量和长度使用 UTF-16 代码单元，跳过越界和切断代理对的实体。模板每插入一次原文就复制并平移对应实体。替换和过滤按 UTF-8 字节位置匹配，再映射实体边界。账号使用 MTProto 实体，机器人使用 `entities` 或 `caption_entities`。两者都不启用 Markdown 解析。后台只渲染文本节点，代码复制直接取原文范围。

- `cover_source` 沿用 `auto`、`original`、`video`、`none`，新增 `video_reply`。取帧策略 `video` 和 `video_reply` 都不使用同组照片做封面。`cover_count` 控制每组封面数量。只有 `video_reply` 读取 `cover_reply_image_limit`，缺省时保留全部原图。两个数量显式指定时均为 1–12。
- 两种回复模式都在预检后用 `reply_ranges` 规划发送。只有同一非空 `grouped_id` 且按相册处理的记录可以合并。生成新封面时，`video` 仅提交视频，`video_reply` 将入选原图和视频放入同一个回复相册。以来源消息 ID 排列相册内的媒体，原图数量上限也按该顺序选取。任务的历史下载顺序保持不变。
- 依据实际发送类型分组，相容的图片和视频共用可视媒体相册。作为文件发送的附件另组，贴纸等单发，每批最多 10 项。每个相册共用一次发送意图。保存前核对整组回执的数量、唯一性和目标会话，按来源索引逐项写回消息 ID。账号与 Bot 均保留图片和视频的补充说明，已在封面出现的相同标题不重复发送。
- 首次提交根消息前将入选图片标为 `cover_image_reply`。它与图片实际作为封面发出后的 `cover_image_confirmed` 互斥。前者仅标记选择结果，回复必须另有 `published_message_ids`，且不能复用根消息 ID。旧记录没有这个标记，修改模板也不会补发历史原图。
- `cover_published` 和 `publish_root_message_id` 由整组共享。生成的图片回执保存在对应视频的 `cover_message_ids`。恢复时已确认的视频和选中的原图独立判断，图片回复没有回执时仍待发送。清理需等待整组完成且每份原件都有自己的回执。

#### 预览回执与分组

1. [预览发送](../src/service/tg/media_pipeline/previews.rs)只对同一非空 `grouped_id`、按相册处理且采用 `cover_reply` 的多视频批次启用截图在前的流程。单视频和已有逐条短片回执的旧批次沿用短片在前的恢复顺序。
2. 预览截图总数按视频顺序均分。按最大 10 项和实际文件类型分批。逐项把截图消息号追加到来源视频的 `preview_frame_message_ids`，更新 `preview_frames_sent`。预览群首张截图的消息号在每个视频上保存为 `preview_reply_to_message_id`。它只表示回复关系，必须在同一组同一预览群内找到对应截图回执，不能当作短片回执或跨群引用主封面。
3. 恢复时跳过已确认的截图。全部截图确认后顺序编码短片，每批最多 10 个。取帧数量为零时直接提交预览相册。按来源顺序保存每个短片独立的 `preview_root_message_id` 并标记完成。未确认的请求走现有人工核对流程。截图已经确认但视频未发出时仍需保留原件。
4. [回执模块](../src/service/tg/receipts.rs)只在整批响应给出一致的相册编号时设置 `published_album_id` 或 `preview_album_id`。账号读取 `grouped_id`，机器人读取 `media_group_id`，对前端一律返回字符串，避免 64 位编号丢失精度。缺少分组信息会记录告警并保留已确认的逐项回执。

本地回归见[多视频预览测试](../src/service/tg/media_pipeline/tests/preview_albums.rs)，覆盖保留原图、双目标、相册内文案、无截图、单帧、超过 10 帧、暂停恢复和无效回执。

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
| `messages.uploadMedia` 返回 `FILE_PART_MISSING (value: 962)` | 表示合并上传媒体时缺少编号 962 的分片。单凭此信息无法判定具体文件、网络原因或上传等待时间。[准备阶段](../src/service/tg/account_publish/album.rs)仅在最终提交前补传，每个文件最多 3 个不同的分块。再次出错仍保留成员位置、原缺块编号和后续原因，见 [#29 故障回归](TG_DOWNLOAD_ISSUE_REVIEW.md#相册补传期间再次失败) |
| 最终消息发送超时、回执缺失或错位 | 保留已确认结果、文件与冻结边界，停止自动发送并提示核对。不能推断整个相册都失败 |
| 单个成员准备失败 | 仅标记该成员。整组阻断理由记录在任务级，不能把错误写给已确认或未处理成员，见 [#25](https://github.com/expary/TGdown/issues/25) |
| 保存失败或已发送后清理失败 | 区分回执是否持久。未持久先保留文件，已持久仅重做必要的本地步骤 |

## 接口兼容与统计口径

`original_file_name` 用于重建原件路径和展开模板。`file_name` 保存处理副本或上传时的最终名称。仅当图片或视频按文件发送且拿到有效回执时，记录 `sent_as_document=true`。原媒体类型继续用于预览和恢复。旧快照缺少这个可选字段时默认为假，界面不推断历史发送方式。该标记描述本次提交方式，不能用来替代消息 ID 或单独授权清理。

[路由](../src/api/tg.rs) 与 [Vue API](../qiluo_vue/src/api/tgdownload/index.ts) 以 `/tg/download` 为共同前缀。服务器外层前缀沿用部署配置。以下是当前下载服务的九个入口，模板和关键词库有各自的处理器。

| 方法与相对路径 | 处理器 | 兼容点 |
| --- | --- | --- |
| `POST /scan` | `scan` | 只扫描，保留顺序参数与旧别名 |
| `POST /download` | `download` | 手动下载允许单独命名，不能混入任务清理范围 |
| `GET /tasks` | `task_list` | 默认保留 `list`、规则和可选运行时进度。`view=analysis` 和 `view=workplace` 返回摘要。`view=download` 按每页 20 张卡片返回，可附带页外选中任务 |
| `GET /tasks/resources` | `task_resources` | 查询参数 `task_id` 和可选 `refresh`。会话统计失败时保留未知值，不能替换成零 |
| `GET /tasks/detail` | `task_detail` | 仅传 `task_id` 返回完整明细。传 `page`、`album_page`、`reply_page` 或筛选条件时按页返回，每页 10 条。相册和回复筛选互斥 |
| `POST /tasks/create` | `create_task` | JSON 请求。指定模板时一并传入 `template_revision`，通过校验后再合并参数 |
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

[详情读取](../qiluo_vue/src/views/Tg/Download/useTaskDetail.ts) 使用可选的 `record_version` 识别两次轮询之间的明细或回执变化。版本只在运行时存在，重启后失效。看板用摘要获得确认数，避免逐任务下载全部历史。

变更后按[迁移与回滚手册](TG_DOWNLOAD_MIGRATION.md)验证。新增写入原因时，同步修改 `Write`、顺序表和[故障测试](../src/service/tg/stg_download/checkpoint/tests.rs)。
