# TG 下载任务迁移、故障测试与回滚

[开发文档](../doc.md) · [职责、状态和提交协议](TG_DOWNLOAD_ARCHITECTURE.md) · [复现记录与验收结果](TG_DOWNLOAD_ISSUE_REVIEW.md) · [实施清单 #21](https://github.com/expary/TGdown/issues/21#issuecomment-8093166000)

本分支已实现 #21 的职责拆分。原始对照为 [faecaab](https://github.com/expary/TGdown/tree/faecaabdb4498947a649b75a273b150f2a3c2db0)。下表保留评审与回退顺序。每项行为修复仍以对应测试、Issue 和部署的提交为准。

- [入口及依赖检查](../tests/check_tg_download_architecture.py) 核对九个下载路由、启动恢复、流水线依赖方向、扫描器和快照写入入口。递归检查子目录，并用[临时副本注入违规调用](../tests/test_tg_download_architecture.py)验证分页模块和同名文件。请求与重启后的数据另由运行测试验证。
- [状态表](../src/service/tg/stg_download/state/tests.rs) 覆盖允许和拒绝入场、同轮暂停与失败、旧取消信号和新执行轮次。[注册表测试](../src/service/tg/stg_download/registry.rs) 让写操作排队，删除任务并复用 ID，证明旧等待者不能写入新任务。
- [故障注入](../src/service/tg/stg_download/checkpoint/tests.rs) 使用真正的 `Checkpoints` 与 `TaskJournal`，存储替身以 JSON 往返模拟已保存的内容。`Reject` 在提交前返回错误，`LoseReply` 在写入后丢失响应。确认失败时还要检查真实临时文件是否保留。
- [跨模块场景](../src/service/tg/stg_download/tests/) 按扫描、下载、调度、重启、回执、转发、清理分组。SQLite 专项使用触发器拒绝终态保存，进程重启脚本则从独立磁盘数据库再次启动后端。

## 迁移顺序

每一步都应可独立编译、测试和回退。先对同一组输入记录现有行为，再移动代码。已知错误用单独的复现用例和修复提交处理，避免把现有缺陷写成永久兼容要求。

| 步骤 | 单次变更范围 | 评审时要看到的证据 | 回退边界 |
| --- | --- | --- | --- |
| 0 固定基线 | 建立合成快照、模拟发送和故障注入夹具。覆盖原八个路由、新增的资源查询及启动恢复入口 | 同一输入的 HTTP 字段、记录顺序、写入原因、发送次数、文件和游标均可比较 | 仅测试改动 |
| 1 共享文件规则 | 提取 `media_files`、测试夹具及其调用点 | 原件路径、UTF-8 长文件名、旧共享路径、文件长度处理一致。生产流水线不再反向引用 `stg_download` | 同时回退共享函数和两侧调用方 |
| 2 接口分离 | 提取 `http / commands / queries`，保留父模块导出 | 路由方法、输入、错误响应和 ID 类型一致。创建与继续仍使用正确规则 | 入口重新指向原实现，不改客户端 |
| 3 状态与恢复 | 提取 `state / records / recovery`，维持原快照与状态字符串 | 表驱动覆盖允许与拒绝转换。旧快照读取后再写、再读，调度资格和逐项回执等价 | 回退转换逻辑，保留原始快照 |
| 4 注册表与提交 | 提取 `registry / checkpoint`，每次迁移一种写入原因。先控制，再冻结和进度，最后发送与收尾 | 检查[八类保存](TG_DOWNLOAD_ARCHITECTURE.md#保存与失败处理)及删除失败。对照写入顺序、内存与数据库两侧结果 | 回退对应调用方和提交策略。一次操作只保留一条实际写入路径 |
| 5 执行与交付 | 按 `scanning → fetch → delivery → runner` 分次移动。保留 `Journal`、调度器与传输额度 | 相册跨边界、暂停、在途操作、部分回执、重启及清理矩阵通过 | 按移动的逆序回退。不得同时运行两个执行器 |
| 6 有证据的优化 | 分开提交活跃索引、启动分批读取、摘要读取和持久化优化 | 相同输入下的语义对照、资源曲线和失败恢复。涉及存储格式时另附升级和降级演练 | 格式变更与结构迁移独立发布，保留可读版本 |

**合并其他分支前**先比较路由表、快照字段、`Journal` 签名、已拆出的子模块和测试。保留已存在的转发计划、资源查询与视频封面代码。若已修复某条 Issue，补对应回归并更新跟踪状态。文件大小只用于寻找维护热点，验收以单向依赖、状态归属和行为证据为准。

## 如何建立对照

使用临时 SQLite、独立媒体目录、脚本化的消息序列和模拟发布端。记录归一化事件，例如 `freeze(25) → begin(16) → send(16) → confirm(16,501) → begin(17)`。在指定事件前后返回错误或终止测试进程。另起进程读库和文件，不能只断言当前内存。

- 来自时钟或分配器的值可固定，记录 ID、相册顺序、目标消息 ID、文件内容、游标和操作先后必须参与比较。检测超时使用可控时钟或同步屏障，避免依赖固定休眠制造竞争。
- 至少准备旧版缺省字段、空会话、冻结相册、只有预览、原样转发、已完成清理、失败重试和含坏行的合成样本。不要拷贝真实账号、群消息或会话文件作为夹具。
- 在提交前拒绝写入和提交后丢失响应是两个场景。后者要读回存储，确认最后一次可见的回执与游标。禁止向真实目标双发来作新旧对照。

## 回归矩阵

用函数名查找现有用例。修改对应模块时还要核对最后一列，逐项标明自动化覆盖与手动验证的范围。

| 场景 | 现有测试入口 | 改动时核对 |
| --- | --- | --- |
| 排队与删除 | `queued_starts_recheck_pause_and_delete_after_admission`、`queued_writer_cannot_target_a_replacement_with_the_same_id` | 写锁等待期间删除成功或失败，旧等待者不会复活任务。删除失败仍可查询 |
| 暂停与继续 | `failed_create_resume_pause_and_delete_do_not_expose_uncommitted_control`、`slow_pause_allows_reads_and_keeps_downloads_completed_during_save` | 写库失败后周期扫描不能启动。延迟保存时另一个下载完成，控制字段合并不能丢记录 |
| 并行下载 | `failed_download_stops_admission_and_drains_active_work` | 一项失败，另一项随后成功，第三项不入场。重启能读回成功项 |
| 跨窗口相册 | `scan_window_finishes_boundary_album_without_consuming_next_group` | 预读下一组首条消息不能越过游标。按数量、日期、全部回溯各跑一次 |
| 监听定位 | `empty_monitor_seed_is_not_repeated` | 首次定位期间暂停与普通暂停分开断言，纯文本增量也能提交扫描边界 |
| 冻结恢复 | `frozen_album_resumes_original_selection_before_new_arrivals` | 到达新消息或修改模板后，仍按已冻结的顺序和规则恢复 |
| 回执一致性 | `journal_rejects_a_bad_second_item_without_changing_the_first` | 第二项身份错误、回执重复或不全，第一项原有回执不被替换 |
| 预览与清理 | `cleanup_requires_durable_receipts_and_ignores_unowned_files` | 主发布成功、预览中断、回执保存失败、删文件后断电分别测试。逐图确认与旧共享路径互不干扰 |
| 模板与账号 | `sqlite_template_sync_and_live_account_names_survive_restart` | 编辑模板与引用词库后从原游标恢复，重启后任务名称与账号资料一致 |
| 最终提交 | `sqlite_worker_resumes_frozen_files_across_failed_cursor_commit` | 写入失败与响应丢失分别重启，对照已提交边界、冻结边界和发送次数 |
| 兼容性 | `sqlite_large_snapshot_recovers_cursor_and_receipts_amid_bad_rows` | 同库混合有效和异常行，其他任务仍可读取。新旧快照往返保留回执和状态 |

### 控制操作与丢失响应

对创建、暂停、继续、删除分别覆盖三种情况。第一轮在提交前拒绝操作，第二轮在真实保存或删除成功后向任务层返回错误。第三轮令回读也失败，检查恢复前禁止新调度和写入，恢复后只能应用经核对的结果。分别记录当前进程的待调度 ID、库中状态、重新加载后的执行资格。删除场景还要从旧排队项尝试入场和冻结，确认数据库中的任务没有重新出现。详见 [#21 故障复现和修复回归](TG_DOWNLOAD_ISSUE_REVIEW.md#控制请求丢失提交结果)。

### 逐步注入发送故障

沿用[消息 16 和 17 的恢复示例](TG_DOWNLOAD_ARCHITECTURE.md#中断恢复示例)。每行使用新建的隔离数据，区分模拟端实际接收与客户端观察到的结果。

| 注入点 | 立即断言 | 重启或手动继续后的断言 |
| --- | --- | --- |
| 冻结存库被拒绝 | 文件传输、发送次数均为 0，旧游标为 15 | 读回最后成功的快照。若保存有冻结批次则优先恢复 |
| 17 的发送前保存失败 | 17 发送次数为 0，16 的 501 保留 | 16 不重复。17 只在重新获准后发送 |
| 相册准备报告缺块后，补读失败或二次合并报错 | 未提交最终发送。只标记失败成员，保留已确认回执 | 两次恢复都能找到首个缺块编号和后续原因。见[缺块诊断回归](TG_DOWNLOAD_ISSUE_REVIEW.md#相册补传期间再次失败) |
| 模拟端收下 17 后断开连接 | 客户端没有 502，不清理文件，不发后续内容 | 保持停止并要求核对。模拟端 17 的接收次数仍为 1 |
| 17 返回 502，确认写库失败 | 内存中的 502 不回滚，不删除文件 | 分别覆盖最后可读快照有、无 502 的情况。缺失时禁止盲目继续 |
| 清理前重新保存失败 | 未执行删除 | 重新确认回执成功后只清理归属明确的文件 |
| 删除后路径同步失败 | 先前持久的主回执仍可读 | 再清理时容忍文件缺失，发送次数不增加 |
| 终态写入被拒绝 | 本轮不能宣布成功，内存仍是 15 和 25 | 若旧快照仍为 15 和 25，完成核对、校验与提交后才变成 25 和空值 |

## 行为问题按模块分工

按代码职责分派修复。以下验收可独立于拆分完成，避免要求一次合并全部修复。

| 模块 | 相关 Issue | 最小验收场景 |
| --- | --- | --- |
| 查询与前端 | [#22](https://github.com/expary/TGdown/issues/22)、[#33](https://github.com/expary/TGdown/issues/33) | 两次轮询状态相同但回执从 1 变 2，详情刷新。串行相册读完前一项后不累加其历史速度 |
| 扫描与选取 | [#23](https://github.com/expary/TGdown/issues/23)、[#37](https://github.com/expary/TGdown/issues/37) | 同会话主发布和预览不循环，其他会话同号消息不误删。5,000 条普通消息后仍有目标时不会误报完成 |
| 文件与视频 | [#24](https://github.com/expary/TGdown/issues/24)、[#30](https://github.com/expary/TGdown/issues/30)、[#35](https://github.com/expary/TGdown/issues/35) | 缺失、空或校验错误的副本先修复。转码失败保留原有可用输出。验证 WebM 输入与无后缀模板 |
| 交付与恢复 | [#25](https://github.com/expary/TGdown/issues/25)、[#28](https://github.com/expary/TGdown/issues/28)、[#31](https://github.com/expary/TGdown/issues/31) | 成员错误不污染整组。倒序相册第二项有唯一文案时仍保留。无封面无标题的视频组重启后不会虚构根消息 |
| 账号上传 | [#29](https://github.com/expary/TGdown/issues/29) | 区分上传准备缺块与最终发送超时，诊断保留到重启后。仅准备失败且确定未发送时才评估重试 |
| 模板和预览 | [#32](https://github.com/expary/TGdown/issues/32)、[#34](https://github.com/expary/TGdown/issues/34)、[#36](https://github.com/expary/TGdown/issues/36) | 固定间隔不受隐藏帧数干扰。过滤链接保留文字换行和标点。原文字面占位符不二次展开 |
| 账号群组缓存 | [#39](https://github.com/expary/TGdown/issues/39) | 第 501 个对话为目标群组时，不能用不完整结果覆盖已知完整缓存。此改动归群组同步模块 |

看板展示另见 [#13](https://github.com/expary/TGdown/issues/13) 至 [#20](https://github.com/expary/TGdown/issues/20)。按实际分支核对数据源。优先对照转发匹配数、部分发布的确认数、轮询失败的失效提示和时间窗口，不用展示值反向修改任务状态。

对 [#93 至 #98 媒体发送](TG_DOWNLOAD_ISSUE_REVIEW.md#八项修复与验收)，普通测试检查图片、附件名称和暂停续发。另运行下面的 `media_pipeline::` 专项，使用本地 FFmpeg、ffprobe 及回环 HTTP 服务检查实际音视频和上传字段。检查 FFmpeg 支持 H.264、VP9、MP3 和 FLAC 编码。

## 单核低内存验收

部署参数见 [TG_LOWMEM](TG_LOWMEM.md)。分开观察任务轮次、同时传输的文件数和 FFmpeg 资源。一个任务名额不等于一个进程只会运行一个文件操作。调度器、手动下载和外部媒体进程的限制范围各不相同。

| 瓶颈 | 固定输入与基线 | 目标与必须保留的保证 |
| --- | --- | --- |
| [#26 锁内查找](https://github.com/expary/TGdown/issues/26) | 顺序完成 5,000 条，当前项均无匹配。按遍历长度推算 2,500 万次检查 | 只在活跃项中维护当前文件，顺序模式可直接清空。比较第二个任务查询和暂停的等待时间，检查乱序结束或命中缓存后的提示 |
| [#27 SQLite 写入量](https://github.com/expary/TGdown/issues/27) | 5,000 条记录，每次只更新一条回执，连续 12 次。累计处理 37,315,602 字节 JSON，属于逻辑写入量 | [分段写入实测与回退](TG_LOWMEM.md#sqlite-分段快照与旧版回退)。任务头、记录变化和游标同事务，覆盖跨组失败、重试、缩短与异常行隔离 |
| [#38 启动常驻记录](https://github.com/expary/TGdown/issues/38) | 20 个已完成任务，每个 5,000 条，空闲 RSS 较空库增加 72.1 MiB | [启动对照与复测](TG_LOWMEM.md#已完成任务的启动内存)。按页读取任务键，已完成的一次性任务保留真实统计。可执行任务在调度前读全冻结记录、索引和回执 |

下表复用 #38 的隔离实测。开发构建、单核配额、900 MiB 内存上限、一个 Tokio 工作线程、临时 SQLite、仅回环网络。各档启动三次取中位数，就绪后 1.5 秒读取后端进程 `VmRSS` 和 `VmHWM`。测试没有登录 Telegram，没有测量真实上传或转码。

| 已完成任务 | 合成记录数 | 就绪后 RSS | 峰值 RSS | 启动到就绪 |
| ---: | ---: | ---: | ---: | ---: |
| 0 | 0 | 61.8 MiB | 61.8 MiB | 115 ms |
| 1 | 5,000 | 70.5 MiB | 70.5 MiB | 316 ms |
| 5 | 25,000 | 83.9 MiB | 85.6 MiB | 821 ms |
| 20 | 100,000 | 133.9 MiB | 169.4 MiB | 2,838 ms |

**复测方法。** 对照相同构建配置、数据生成方式、系统资源上限和采样时点。分别记录 1,000 与 5,000 条下的活跃项查找次数，100、1,000 与 5,000 条下的 12 次回执快照大小，以及上表四档启动 RSS。数据库提交量可按 SQLite 的 `length(CAST(snapshot_json AS BLOB))` 统计，磁盘写入需另测。保留原始数据与中位数，补充并发查询的 P95 延迟和回执读回结果。若代价从启动移到详情读取，还要测首次打开、连续翻页和并发读取时的峰值。

结构迁移先证明行为等价。优化提交再证明目标指标随历史增长的趋势改善，不能靠跳过必要快照、丢历史、关闭校验或降低确认精度换取更快结果。以上数据仅用于同条件对比，不作为生产内存承诺。

## 可执行验证

在仓库根目录、独立测试环境中运行。先按[前端维护指南](TG_FRONTEND_GUIDE.md)安装锁文件对应依赖并准备前端配置。Linux 构建需要项目所用的 Rust 工具链、SQLite 开发库和 pkg-config。专项视频测试需要带 libx264 的 FFmpeg 和 ffprobe。常规 Rust 测试已包含写入故障矩阵，不需要 Telegram 账号。涉及真实数据库或网络的用例单独运行。

### 常规检查

~~~sh
set -e
python3 tests/check_tg_download_architecture.py
python3 -B tests/test_tg_download_architecture.py
rustfmt --edition 2021 --check src/service/tg/stg_download.rs
cargo test --locked -j 1 --lib -- --test-threads=1
(cd qiluo_vue && pnpm run check:tg && pnpm run check:tg:compile)
~~~

### 独立进程运行专项用例

部分测试依赖进程级配置，逐个运行。示例用 OpenSSL 为每个测试生成临时密钥。先确认筛选结果确实包含预期用例，避免测试改名后出现零用例通过。`profile_mysql_receipt_encoding` 测量编码，在真实 MySQL 上的写入验证另见[专项说明](TG_FULL_AUDIT.md#复测方法)。

~~~sh
set -e
for scenario in lowmem_profile_loads_one_pool_and_bounded_workers \
  sqlite_worker_resumes_frozen_files_across_failed_cursor_commit \
  sqlite_pause_interrupts_stalled_ffmpeg_and_releases_only_slot \
  sqlite_template_sync_and_live_account_names_survive_restart \
  sqlite_completed_history_is_loaded_only_for_detail_and_never_rewritten \
  sqlite_idle_monitor_details_and_resume_use_the_same_durable_version \
  sqlite_album_repair_errors_survive_two_restarts \
  sqlite_lost_control_replies_preserve_admission_and_deletion \
  overview_uses_the_correct_account_and_keeps_task_state \
  media_pipeline:: profile_dashboard_queries \
  profile_monitor_snapshots profile_mysql_receipt_encoding
do
  env environment=lowmem TGDOWN_DATABASE_URL='sqlite::memory:' \
    TGDOWN_JWT_SECRET="$(openssl rand -hex 32)" \
    cargo test --locked -j 1 --lib "$scenario" -- --ignored --test-threads=1 --nocapture
done
~~~

### SQLite 进程重启

[重启脚本](../tests/tg_sqlite_restart.py) 使用独立工作目录、临时数据库和回环端口。需要 Python 3、已构建的后端与前端静态文件。运行前确认使用临时输出目录。

~~~sh
set -e
cargo build --locked -j 1 --bin qiluo
out=$(mktemp -d)
(cd qiluo_vue && VITE_API_BASE_PATH=/api pnpm run build:pro --outDir "$out/web")
python3 tests/tg_sqlite_restart.py target/debug/qiluo "$out/web"
~~~

常规测试、离线模拟和实网验收分别记录。SQLite 重启通过不能证明真实 Telegram 权限、限流和断网后的远端接收情况。MySQL 故障注入使用单独的空测试库，不能指向业务数据库。

## 发布与回滚

**涉及 #27 时先检查 SQLite 存储格式。** 已有分段任务时，老版本无法直接读取新库。[导出旧版副本](TG_LOWMEM.md#sqlite-分段快照与旧版回退)后再切换，记录最后一次发送和回执。此步骤与 #21 的纯代码拆分可分别审查。

1. **发布前**记录提交、数据库版本和快照格式。暂停重要任务，等待在途操作结束，记录主目标、预览目标的最后回执、已提交游标和待提交边界。备份一致的数据库与必要媒体文件，并用目标版本验证能读取备份。
2. **切换时**保证同一任务库只有一个执行实例。先验证列表、详情和已暂停任务的只读状态，再用隔离任务验证恢复、继续和清理。核对等待队列与实际执行数。有未确认发送的任务保持停止。
3. **停止条件**包括已确认内容再次被发送、未完成批次游标前移、未知发送自动重试、任务归属以外的文件被删除，或旧快照无法读取。停止相关执行，保存诊断，核对远端结果后再决定恢复路径。
4. **只改结构时**确认旧版本能读当前快照后回退二进制，保留最新已确认数据。回退代码不会撤回已经送达的 Telegram 消息，不要用旧库覆盖较新的回执。
5. **涉及存储格式时**另做迁移。先验证旧数据读取、分批转换、失败中断和重新运行，再核对记录数、顺序、回执、文件归属和游标。旧程序不识别新格式时，先执行已验证的反向转换或隔离恢复备份并核对增量回执，禁止直接切换后自动调度。

## 提交评审模板

~~~text
基线与本次变更范围
移动的函数、依赖方向和保留的公开入口
受影响的任务状态、写库原因和失败分支
旧快照读写、重启后的已提交游标和待提交边界
模拟端实际收到的消息数、持久回执和剩余文件
测试命令、通过数量、跳过项及未覆盖的实网条件
资源对照与测试环境（性能变更填写）
回退方式、数据兼容范围及关联 Issue
~~~
