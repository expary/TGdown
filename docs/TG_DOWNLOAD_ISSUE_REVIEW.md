# 下载任务拆分、分片与媒体发送复核

[开发文档](../doc.md) · [模块与锁顺序](TG_DOWNLOAD_ARCHITECTURE.md) · [故障测试与回滚](TG_DOWNLOAD_MIGRATION.md)

## 八项修复与验收

2026 年 12 月 27 日，以 [main 96d34d7](https://github.com/expary/TGdown/tree/96d34d7c4b7c8452e7289350c4ef10c8d6ed3cf3) 为基线复核。这一版已包含任务拆分、相册逐项准备和媒体兼容处理。本次补齐提交结果丢失、缺块诊断、实际发送方式和文件名的一致性检查。下文分别记录历史故障和现行行为，便于对照部署版本。

| 问题 | 当前行为 | 回归依据 |
| --- | --- | --- |
| [#21](https://github.com/expary/TGdown/issues/21) 任务拆分与状态提交 | 创建、暂停、继续和删除出错后回读写库。结果不明时单独阻止这个任务继续工作 | [控制操作](#控制请求丢失提交结果)和[嵌套模块检查](#模块检查遗漏了分页代码) |
| [#29](https://github.com/expary/TGdown/issues/29) 相册缺块 | 仅在最终提交前补块。后续错误仍保留成员、缺块编号和失败阶段 | [补传及重启恢复](#相册补传期间再次失败) |
| [#93](https://github.com/expary/TGdown/issues/93) WebP 与相册 | 照片模式可将符合条件的不透明静态 WebP 转为 JPEG。透明或动态 WebP 保留原件并单独作为文件发送 | [图片及分组测试](../src/service/tg/media_pipeline/delivery_cases.rs)覆盖相邻两张 WebP、两侧文档、封面、说明、回执和暂停续发 |
| [#94](https://github.com/expary/TGdown/issues/94) VP9 WebM 与 MP4 混发 | 原样 WebM 按文件拆出。账号路径中，样本 MP4 与 MKV 仍可同组。回执旁显示「按文件发送」 | [WebM 组合测试](../src/service/tg/media_pipeline/tests/attachments.rs)检查账号分组和属性。模拟 Bot 收到 501 后暂停，恢复后仅发 MP4，得到 502 |
| [#95](https://github.com/expary/TGdown/issues/95) 哈希改写损坏附件 | 停用旧选项 `checksum_rewrite`，只计算所选摘要。文件处理页提示旧选项已停用 | [旧配置测试](../src/service/tg/media_pipeline/tests/attachments.rs)对照两次准备的 MP3、FLAC、UTF-8 文本和压缩 TGS 的字节、长度、SHA-256 与上传字段 |
| [#96](https://github.com/expary/TGdown/issues/96) 损坏视频仍提交 | 遇到视频解码错误或转换失败中止本轮，保留原件，指出消息和文件 | [同长度损坏测试](../src/service/tg/media_pipeline/tests/attachments.rs)使用元数据可读的 MP4，覆盖原样、重封装、转码、标题和封面回复。请求和发送标记均为零 |
| [#97](https://github.com/expary/TGdown/issues/97) 图片像素预检 | 在大小和内存限制内检查像素与文件完整性。失败定位到来源消息和文件名 | [图片故障注入](../src/service/tg/media_pipeline/delivery_cases.rs)覆盖同长度损坏 PNG、截断 JPEG 及准备后被改写的副本，整批阻断 |
| [#98](https://github.com/expary/TGdown/issues/98) 模板文件名和 MIME | 按可识别格式补齐或纠正模板后缀，保留数字集数。上传和详情使用最终名称，源文件路径仍依据原名 | [附件名称与重载](../src/service/tg/media_pipeline/tests/attachments.rs)及[封装与转码](../src/service/tg/media_pipeline/delivery_cases.rs)覆盖缺失、冲突、重复后缀、长 Unicode、文件模式和实际容器变化 |

**复核边界**　账号侧使用本地上传替身和实际的准备、分类、切块代码。Bot 请求由回环 HTTP 服务接收。这组测试验证本地决策和提交数据，不连接真实会话。Telegram 服务端是否接受具体素材、客户端如何展示，仍取决于实际投递结果。

历史分段的大小、共享和事务回滚见[历史分段和快照共享](#历史分段和快照共享)。启动内存与查询边界见[归档与分页](#归档与分页)。两者与 Telegram 上传分块分别验收。

## 控制请求丢失提交结果

**现行行为**　[控制提交层](../src/service/tg/stg_download/checkpoint/control.rs)区分写入成功、明确拒绝和结果未知。HTTP 客户端断开后，已开始的控制操作仍会完成核对。创建先写库再注册。对已有任务，核对过程持有该任务的写锁，释放全局注册表锁。回读使用写库，先核对任务 ID、创建时间、账号与来源，再比较候选快照的完整指纹。

| 回读结果 | 处理 |
| --- | --- |
| 创建或变更与候选完全一致 | 视为提交成功。只合并控制字段，保留等待中完成的下载和回执。恢复已归档任务时重建明细索引 |
| 创建明确不存在，或暂停和继续未生效 | 创建未成功时不注册。旧任务维持先前状态。没有确认暂停之前不取消正在执行的下载 |
| 删除时明确返回任务不存在 | 移出注册表。旧写锁的等待者失效，不能写入同 ID 的替代任务 |
| 删除时原实例仍存在 | 保留原任务和明细。查询异常、损坏分段或同 ID 的其他实例均不能证明删除成功 |
| 回读也失败，或目标状态相同但记录不一致 | 在内存标记 `pending_control`，列表显示错误并暂停新调度、模板切换和进一步写入。正常轮询每 15 秒尝试核对，也可通过控制请求触发核对 |

创建结果待核对时，相同参数重试会忽略本次新分配的 ID 和时间，优先查回原任务。匹配只覆盖当前进程仍待核对的创建。进程重启后以持久快照为准。操作人员应先刷新列表，按任务 ID、时间、游标和目标会话确认结果，避免重复创建。已经发出的消息在核对期间返回回执时先保留在内存。若工作线程停在未确认的收尾，仍须人工核对，不能自动补发或推进游标。

### 修复前的复现方法

原复核对象为 [54c2e9a](https://github.com/expary/TGdown/tree/54c2e9aeddf1412fc5f7ffb19f2e867c5ea28494)。当时 [main 7bf3083](https://github.com/expary/TGdown/tree/7bf3083e8e83fdb61685f89eef34facfcafcab15) 尚未包含拆分。下表记录当时的故障。

1. 在独立进程中使用空的 `sqlite::memory:`。用 [checkpoint 测试](../src/service/tg/stg_download/checkpoint/tests.rs) 的 `SnapshotStore` 接口包一层存储。保留原有 `Reject` 对照，另外让 `save` 和 `delete` 先等待真实 SQLite 操作成功，再向调用者返回模拟错误。注入点在持久化层向任务层返回结果的位置。
2. 使用无历史、一次性的 `pending` 任务。每次操作后分别读取 [注册表](../src/service/tg/stg_download/registry.rs)、[待调度 ID](../src/service/tg/stg_download/runner.rs) 和 [数据库记录](../src/model/tg/download_persistence/load.rs)。用 [restore_snapshot](../src/service/tg/stg_download/recovery.rs) 重建状态并重新注册，复核 `can_start` 和 `ready_ids`。全程不启动网络工作线程。
3. 删除后先确认数据库中该任务已消失。在旧内存项上调用 `state::admit`，将来源消息 16、边界 25 交给 `freeze`，然后再查库。这里用合成扫描结果代替 Telegram 请求。

| 操作 | 调用返回错误后的内存 | SQLite 实际结果 | 复核结果 |
| --- | --- | --- | --- |
| 创建 | 尚未注册，当前进程不调度 | 已保存 `pending` | 重新加载后具备执行资格 |
| 暂停排队任务 | 仍为 `pending`，仍可调度 | 已保存 `paused` | 重新加载后才停止 |
| 继续暂停任务 | 仍为 `paused`，不能调度 | 已保存 `pending` | 重新加载后具备执行资格 |
| 删除排队任务 | 旧任务仍在待调度集合内 | 删除后查询为 0 条 | 模拟入场并冻结后重新出现 1 条，待提交边界为 25 |

当时创建、控制和删除在存储返回错误时提前结束。删除路径因此没有执行 `writer.remove()`。旧项仍通过 [入场判断](../src/service/tg/stg_download/state.rs)，后续 [SQLite 保存](../src/model/tg/download_persistence/sqlite.rs) 允许插入缺失的任务头。单任务写锁保证调用顺序，但无法单独确定上一笔提交的结果。

### 控制操作回归

[独立 SQLite 场景](../src/service/tg/stg_download/checkpoint/tests/control.rs)在真实提交之后注入失败，分别对照注册表、待调度集合、持久快照与重启资格。在删除时让旧写入排队，再以相同 ID 创建另一实例，检查旧进度、冻结、确认和收尾都无法把旧记录写回来。

[存储替身](../src/service/tg/stg_download/checkpoint/tests.rs)另行覆盖拒绝写入、回读中断、恢复时明细被篡改、迟到的回执及 65 条记录的归档恢复。`BeforeSend` 未确认时禁止发送，`Confirm` 未确认时保留回执和文件，`Finish` 未确认时内存游标不前移。[模板切换](../src/service/tg/stg_download/checkpoint/template.rs)也按完整指纹核对，待确认的控制操作优先。

## 模块检查遗漏了分页代码

[架构检查](../tests/check_tg_download_architecture.py) 通过了原始提交。另行递归核对生产源码，下载服务中的 `save_state` 和 `delete_state` 调用均在 [checkpoint.rs](../src/service/tg/stg_download/checkpoint.rs)。以下变动只在临时副本中用于测试检查脚本，每次检查后恢复文件。

| 在生产模块临时增加一次直接调用 | 检查进程退出码 | 结果 |
| --- | ---: | --- |
| `queries.rs` 调用 `save_state` | 1 | 能检出 |
| [queries/detail_page.rs](../src/service/tg/stg_download/queries/detail_page.rs) 调用 `save_state` | 0 | 漏检 |
| [queries/download_page.rs](../src/service/tg/stg_download/queries/download_page.rs) 调用 `delete_state` | 0 | 漏检 |

原脚本只枚举第一层。现已递归检查生产模块，以相对路径识别唯一允许写库的适配器，排除测试目录和测试夹具。[脚本回归](../tests/test_tg_download_architecture.py)在临时副本中注入上表三组调用，另测同名伪适配器、新增子目录、内联测试之后的生产代码和媒体反向依赖。CI 同时执行正例与负例。

## 相册补传期间再次失败

[账号发布](../src/service/tg/account_publish.rs) 逐个上传成员并取得媒体引用，全部准备好后才提交相册。[分块处理](../src/service/tg/account_publish/album.rs) 使用原上传 ID 和同一个已打开文件。每个文件最多补传 3 个不同的分块，编号从 0 开始。重复报缺、越界、缩略图编号有歧义时停止。最终发送结果未知时，不自动重发。

### 修复前的缺块复现

使用 `album::tests` 的模拟存储和稀疏文件。文件长度为 `963 × 512 KiB + 17 B`，共 964 块。第一次合并返回 `FILE_PART_MISSING`，编号 962。将实际返回的错误按第 2/2 个待发成员归属到消息 18。消息 16 已确认回执 501，17 和 18 尚未确认。经过 [成员错误归属](../src/service/tg/delivery_error.rs)、[记录更新](../src/service/tg/stg_download/records.rs) 和收尾后，连续两次保存到临时 SQLite 并调用恢复逻辑。

| 后续事件 | 补传请求数 | 两次恢复后的摘要和明细 |
| --- | ---: | --- |
| 模拟端拒收补传块 | 1 | 保留 `FILE_PART_MISSING`、962 和第 2/2 个文件 |
| 读块前把文件截到 `962 × 512 KiB + 16 B` | 0 | 保留成员位置和 `early eof`，丢失原缺块信息 |
| 补传成功，再次合并返回模拟 RPC 500 | 1 | 保留成员位置和后续合并错误，丢失原缺块信息 |

三组均保留回执 501，消息 17 未被写入错误。已提交游标为 15，待提交边界为 25。恢复后任务为 `error`，要求人工核对，未进入自动调度。上述模拟验证了本地错误处理，无法判定真实 Telegram 首次报缺的原因。

### 诊断修复验收

[准备阶段](../src/service/tg/account_publish/album.rs)把首次报缺与后续补传块号、阶段和最终原因一起向上返回。错误中保留相册成员位置，避免将上传文件内容、账号或会话凭据写入缺块诊断。任务摘要只有通用提示时，[重启恢复](../src/service/tg/stg_download/recovery.rs)从未完成成员补入详情，保留已有存储错误与人工核对提示，重复恢复不会再次拼接。

`sqlite_album_repair_errors_survive_two_restarts` 分别注入补读失败、远端拒收、补传 RPC 失败、再次合并失败和缺少媒体引用。每种故障连续保存、加载两轮。摘要和消息 18 均须包含 `FILE_PART_MISSING`、962、第 2/2 个文件和后续原因。检查回执 501、游标 15、冻结边界 25 和未出错的消息 17 不变。[发送状态回归](../src/service/tg/stg_download/tests/receipts.rs)另测最终提交超时，结果未知时保留发送中标记和本地文件，禁止自动再次发送。

## 历史分段和快照共享

| 层次 | 边界 | 本次验证 |
| --- | --- | --- |
| [SQLite 持久化](../src/model/tg/download_persistence/sqlite.rs) | 记录数 ≤ 32 时内联。超过 32 后每组最多 32 条 | 用 31、32、33、63、64、65、127、128、129、257 条依次保存，再缩到 128、33、32、1 条。每次读回核对，分段后改末条只写 1 组，重复保存写 0 组。两种保存均写任务头 |
| [内存记录](../src/model/tg/record_history.rs) | 每块 128 条，可包含 4 个 SQLite 分组 | 保留旧快照再改末条，旧回执不变。10 万条并发快照测试覆盖缓存命中、失败、取消和成功四种结果 |
| [事务失败](../src/model/tg/download_persistence/sqlite_tests.rs) | 任务头、变化分组和尾段清理共同提交 | 中间组写入失败后回读旧游标、回执和完整尾段。撤销拒写条件后可以重新提交 |

### 复测数据

合成监听任务依次更新最后 12 条回执。用触发器统计任务头 JSON、分组正文和分组摘要的逻辑字节数。每档都写入 12 次任务头和 12 次分组，读回结果与预期一致。下表不表示磁盘实际写入量。

| 历史条数 | [#27 原始记录](https://github.com/expary/TGdown/issues/27) | 早期复核 | 八项修复后复测 |
| ---: | ---: | ---: | ---: |
| 100 | 763,410 | 191,858 | 191,558 |
| 1,000 | 7,459,602 | 142,838 | 142,538 |
| 5,000 | 37,315,602 | 143,130 | 142,830 |

各版本的头字段可能不同，评估分段效果应先比较实际写入的组数。修复后使用 10 万条文件型 SQLite 样本，首次写入 3,125 组。修改末条写入 1 组，共 22,088 字节，早期复核为 22,113 字节。内容不变或只改游标均写 0 组。跨 3 组修改写入 3 组。本次核对组数、逻辑字节与最终读回，分配器测得的额外堆峰值见[低配实测](TG_LOWMEM.md#sqlite-分段快照与旧版回退)。仍需遍历分组摘要，大任务的保存时间会随历史增长。

## 归档与分页

[启动恢复](../src/model/tg/download_persistence/load.rs) 每页读取 64 个任务 ID，再按任务加载快照。已完成的一次性任务，以及满足 [归档条件](../src/service/tg/stg_download/archive.rs) 的暂停或失败监听任务，可释放明细。冻结批次、历史扫描中间页、缺失回执等情况须保留可恢复状态。继续前重新验证历史，失败时保持停止，禁止用空摘要覆盖原始记录。

[#60](https://github.com/expary/TGdown/issues/60) 和 [#84](https://github.com/expary/TGdown/issues/84) 限制了下载页返回和渲染的数量。Chromium 模拟接口复测中，20、100、500 个任务的列表响应分别为 5,598、5,599、5,599 字节。后端 [detail](../src/service/tg/stg_download/queries.rs) 会先取得完整任务记录，已归档任务还要验完整快照，再由 [detail_page](../src/service/tg/stg_download/queries/detail_page.rs) 汇总并截取页面。后续评估冷查询时，应分开记录数据库读取量、服务端峰值、首屏耗时和响应字节数。

## 验证范围

[本次代码 9753ca7](https://github.com/expary/TGdown/tree/9753ca783df33660931c48e3e3e34283a6dd5d09) 通过 285 项常规 Rust 测试、8 个独立场景、19 项媒体专项、SQLite 进程重启、架构检查及其 5 组脚本回归。另行运行 7 项本地配置和性能用例，包括 MySQL 快照编码。没有连接外部 MySQL 或 Telegram。前端通过类型检查、静态检查、生产构建和 30 个 Chromium 场景。新增的两个 SQLite 场景与三项实际音视频用例列入 [CI](../.github/workflows/ci.yml)，测试筛选不到目标时检查失败。

[历史版本 54c2e9a 的 CI](https://github.com/expary/TGdown/actions/runs/52124224239) 完成了 Rust、SQLite、Vue 和 Docker 媒体环境检查。本地隔离复跑了 257 项常规 Rust 测试、5 项独立场景、14 项媒体测试、前端回归和 26 项 Chromium 场景。控制请求丢失结果、二次上传错误、分组边界和嵌套目录检查使用临时测试副本，未纳入原提交的 CI。故障复现成功只说明观察到了上述现象。

在独立测试环境按[迁移与故障测试](TG_DOWNLOAD_MIGRATION.md#可执行验证)准备依赖。下面的命令运行仓库已有的检查和性能用例。记录每条命令的实际测试数量，筛选出 0 项时需核对用例名。

~~~sh
set -eu
python3 tests/check_tg_download_architecture.py
python3 -B tests/test_tg_download_architecture.py
cargo test --locked --lib stg_download::checkpoint::tests -- --test-threads=1
cargo test --locked --lib account_publish::album::tests -- --test-threads=1
for scenario in sqlite_lost_control_replies_preserve_admission_and_deletion sqlite_album_repair_errors_survive_two_restarts; do
  env environment=lowmem TGDOWN_DATABASE_URL='sqlite::memory:' TGDOWN_JWT_SECRET="$(openssl rand -hex 32)" \
    cargo test --locked --lib "$scenario" -- --ignored --test-threads=1
done
cargo test --locked --lib media_pipeline:: -- --test-threads=1
cargo test --locked --lib media_pipeline:: -- --ignored --test-threads=1
for n in 100 1000 5000; do
  TGDOWN_BENCH_RECORDS=$n cargo test --locked --lib profile_sqlite_receipt_writes -- --ignored --nocapture
done
TGDOWN_BENCH_RECORDS=100000 cargo test --locked --lib profile_sqlite_history -- --ignored --nocapture
cargo test --locked --lib profile_overlapping_history -- --ignored --nocapture
~~~
