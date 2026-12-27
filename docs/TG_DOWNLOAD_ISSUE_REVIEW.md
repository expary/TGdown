# 下载任务拆分与分片复核

[开发文档](../doc.md) · [模块与锁顺序](TG_DOWNLOAD_ARCHITECTURE.md) · [故障测试与回滚](TG_DOWNLOAD_MIGRATION.md)

2026 年 12 月 27 日复核了 [修复分支 54c2e9a](https://github.com/expary/TGdown/tree/54c2e9aeddf1412fc5f7ffb19f2e867c5ea28494)。当时 [main 7bf3083](https://github.com/expary/TGdown/tree/7bf3083e8e83fdb61685f89eef34facfcafcab15) 尚未包含这次拆分。下表记录该版本的验收结果，部署前请核对实际版本。

| 要查的问题 | 复核结果 | 下一步 |
| --- | --- | --- |
| [#21](https://github.com/expary/TGdown/issues/21) 下载任务拆分 | 九个 HTTP 入口和启动恢复入口保留，七类写入已集中。控制操作丢失提交结果时，调度状态仍可能与数据库冲突 | [修复结果不确定时的处理](#控制请求丢失提交结果)，[补齐对子目录的检查](#模块检查遗漏了分页代码) |
| [#29](https://github.com/expary/TGdown/issues/29) 相册上传缺块 | 可以按文件补传，补传后遇到第二个异常时仍会丢失原缺块信息 | [同时保留原始缺块和后续错误](#相册补传期间再次失败) |
| [#27](https://github.com/expary/TGdown/issues/27)、[#89](https://github.com/expary/TGdown/issues/89)、[#91](https://github.com/expary/TGdown/issues/91) 历史分段 | 单条回执只重写对应的 SQLite 分组。暂停和详情读取持有的旧快照不受新写入影响 | [保留分组边界、回滚和并发回归](#历史分段和快照共享) |
| [#38](https://github.com/expary/TGdown/issues/38)、[#88](https://github.com/expary/TGdown/issues/88) 启动与恢复 | 允许归档的历史在保存成功后释放，详情和手动继续会重新验证持久化数据 | [核对归档条件与读取开销](#归档与分页) |

## 控制请求丢失提交结果

**优先处理删除后重新出现的任务。** 用户看到请求失败时，数据库可能已经完成操作。此时立即重建或重复点击继续，可能让两个任务同时处理同一批消息。排查时记录任务 ID、操作时间、列表状态、数据库中的任务状态、最近游标和未决回执。涉及发布时还需核对目标会话。模拟测试只判断执行资格和数据库变化，未实际发送消息。

### 复现方法

1. 在独立进程中使用空的 `sqlite::memory:`。用 [checkpoint 测试](../src/service/tg/stg_download/checkpoint/tests.rs) 的 `SnapshotStore` 接口包一层存储。保留原有 `Reject` 对照，另外让 `save` 和 `delete` 先等待真实 SQLite 操作成功，再向调用者返回模拟错误。注入点在持久化层向任务层返回结果的位置。
2. 使用无历史、一次性的 `pending` 任务。每次操作后分别读取 [注册表](../src/service/tg/stg_download/registry.rs)、[待调度 ID](../src/service/tg/stg_download/runner.rs) 和 [数据库记录](../src/model/tg/download_persistence/load.rs)。用 [restore_snapshot](../src/service/tg/stg_download/recovery.rs) 重建状态并重新注册，复核 `can_start` 和 `ready_ids`。全程不启动网络工作线程。
3. 删除后先确认数据库中该任务已消失。在旧内存项上调用 `state::admit`，将来源消息 16、边界 25 交给 `freeze`，然后再查库。这里用合成扫描结果代替 Telegram 请求。

| 操作 | 调用返回错误后的内存 | SQLite 实际结果 | 复核结果 |
| --- | --- | --- | --- |
| 创建 | 尚未注册，当前进程不调度 | 已保存 `pending` | 重新加载后具备执行资格 |
| 暂停排队任务 | 仍为 `pending`，仍可调度 | 已保存 `paused` | 重新加载后才停止 |
| 继续暂停任务 | 仍为 `paused`，不能调度 | 已保存 `pending` | 重新加载后具备执行资格 |
| 删除排队任务 | 旧任务仍在待调度集合内 | 删除后查询为 0 条 | 模拟入场并冻结后重新出现 1 条，待提交边界为 25 |

[创建、控制、删除](../src/service/tg/stg_download/checkpoint.rs) 在存储返回错误时提前结束。删除路径因此没有执行 `writer.remove()`。旧项仍通过 [入场判断](../src/service/tg/stg_download/state.rs)，后续 [SQLite 保存](../src/model/tg/download_persistence/sqlite.rs) 允许插入缺失的任务头。单任务写锁保证调用顺序，但无法单独确定上一笔提交的结果。

### 关闭前应验证

- 区分明确拒绝、已经提交但未收到结果、回读也失败。对无法判断的操作，先暂停该任务的新调度，在同一任务的串行控制下核对持久化状态。核对期间不持有全局任务表锁。
- 创建重试可以定位原请求，避免生成第二个执行者。暂停已提交时不再接纳新工作，明确失败时保留正在下载的结果。继续只有在能确认状态时才能入场。
- 删除已提交时，旧排队项和延迟保存都不能重新创建任务。删库后复查、下一次轮询、重载、同 ID 新实例四个时点都要验证。明确拒绝删除时，原任务仍可见且记录完整。
- 每种结果均检查发送次数、已确认回执、未决标记、文件、已提交游标和冻结边界。保留 `BeforeSend` 写入失败时零发送、`Confirm` 失败时保留内存回执和文件、`Finish` 失败时内存游标不前移的既有测试。

### 模板同步的额外检查

同日另在本地开发副本中检查了新增的 `Write::Template`，该变更不在上述 `54c2e9a` 内。模板变更保存未获确认时，代码会回读完整快照，核对指纹后决定是否采用新版本。18 项提交层测试及 1 项独立 SQLite 恢复测试通过。对同一份副本再次注入上表四种故障，结果相同。后续可参考模板回读方式处理控制请求。删除需要另行核实任务是否仍存在、是否为同一实例，避免旧任务影响重用该 ID 的新任务。

## 模块检查遗漏了分页代码

[架构检查](../tests/check_tg_download_architecture.py) 通过了原始提交。另行递归核对生产源码，下载服务中的 `save_state` 和 `delete_state` 调用均在 [checkpoint.rs](../src/service/tg/stg_download/checkpoint.rs)。以下变动只在临时副本中用于测试检查脚本，每次检查后恢复文件。

| 在生产模块临时增加一次直接调用 | 检查进程退出码 | 结果 |
| --- | ---: | --- |
| `queries.rs` 调用 `save_state` | 1 | 能检出 |
| [queries/detail_page.rs](../src/service/tg/stg_download/queries/detail_page.rs) 调用 `save_state` | 0 | 漏检 |
| [queries/download_page.rs](../src/service/tg/stg_download/queries/download_page.rs) 调用 `delete_state` | 0 | 漏检 |

脚本使用 `SERVICE.glob('*.rs')`，只检查第一层。建议递归枚举生产模块，排除测试模块和夹具，用相对路径识别允许写入的文件。把上表三组负例和原始源码正例都纳入回归。新增嵌套模块后也应自动受检。

## 相册补传期间再次失败

[账号发布](../src/service/tg/account_publish.rs) 逐个上传成员并取得媒体引用，全部准备好后才提交相册。[分块处理](../src/service/tg/account_publish/album.rs) 使用原上传 ID 和同一个已打开文件。每个文件最多补传 3 个不同的分块，编号从 0 开始。重复报缺、越界、缩略图编号有歧义时停止。最终发送结果未知时，不自动重发。

### 缺块复现

使用 `album::tests` 的模拟存储和稀疏文件。文件长度为 `963 × 512 KiB + 17 B`，共 964 块。第一次合并返回 `FILE_PART_MISSING`，编号 962。将实际返回的错误按第 2/2 个待发成员归属到消息 18。消息 16 已确认回执 501，17 和 18 尚未确认。经过 [成员错误归属](../src/service/tg/delivery_error.rs)、[记录更新](../src/service/tg/stg_download/records.rs) 和收尾后，连续两次保存到临时 SQLite 并调用恢复逻辑。

| 后续事件 | 补传请求数 | 两次恢复后的摘要和明细 |
| --- | ---: | --- |
| 模拟端拒收补传块 | 1 | 保留 `FILE_PART_MISSING`、962 和第 2/2 个文件 |
| 读块前把文件截到 `962 × 512 KiB + 16 B` | 0 | 保留成员位置和 `early eof`，丢失原缺块信息 |
| 补传成功，再次合并返回模拟 RPC 500 | 1 | 保留成员位置和后续合并错误，丢失原缺块信息 |

三组均保留回执 501，消息 17 未被写入错误。已提交游标为 15，待提交边界为 25。恢复后任务为 `error`，要求人工核对，未进入自动调度。上述模拟验证了本地错误处理，无法判定真实 Telegram 首次报缺的原因。

### 诊断修复验收

`confirm` 在补读失败或再次合并发生其他错误时只向上返回最新错误。[恢复逻辑](../src/service/tg/stg_download/recovery.rs) 只能使用已经写入任务和明细的错误信息。应在准备阶段保留成员位置、原缺块编号、补传阶段和最终原因，避免记录文件内容、账号或会话凭据。验收时再覆盖补传请求本身报错、同一块再次报缺、多个不同缺块以及最终发送超时。重复恢复不得重复拼接提示，已确认成员不得重新发送。

## 历史分段和快照共享

| 层次 | 边界 | 本次验证 |
| --- | --- | --- |
| [SQLite 持久化](../src/model/tg/download_persistence/sqlite.rs) | 记录数 ≤ 32 时内联。超过 32 后每组最多 32 条 | 用 31、32、33、63、64、65、127、128、129、257 条依次保存，再缩到 128、33、32、1 条。每次读回核对，分段后改末条只写 1 组，重复保存写 0 组。两种保存均写任务头 |
| [内存记录](../src/model/tg/record_history.rs) | 每块 128 条，可包含 4 个 SQLite 分组 | 保留旧快照再改末条，旧回执不变。10 万条并发快照测试覆盖缓存命中、失败、取消和成功四种结果 |
| [事务失败](../src/model/tg/download_persistence/sqlite_tests.rs) | 任务头、变化分组和尾段清理共同提交 | 中间组写入失败后回读旧游标、回执和完整尾段。撤销拒写条件后可以重新提交 |

### 复测数据

合成监听任务依次更新最后 12 条回执。用触发器统计任务头 JSON、分组正文和分组摘要的逻辑字节数。每档都写入 12 次任务头和 12 次分组，读回结果与预期一致。下表不表示磁盘实际写入量。

| 历史条数 | [#27 原始记录](https://github.com/expary/TGdown/issues/27)的字节数 | 本次字节数 |
| ---: | ---: | ---: |
| 100 | 763,410 | 191,858 |
| 1,000 | 7,459,602 | 142,838 |
| 5,000 | 37,315,602 | 143,130 |

10 万条文件型 SQLite 样本首次写入 3,125 组。修改末条写入 1 组，共 22,113 字节。内容不变或只改游标均写 0 组。跨 3 组修改写入 3 组。本次核对组数、逻辑字节与最终读回，分配器测得的额外堆峰值见[低配实测](TG_LOWMEM.md#sqlite-分段快照与旧版回退)。仍需遍历分组摘要，大任务的保存时间会随历史增长。

## 归档与分页

[启动恢复](../src/model/tg/download_persistence/load.rs) 每页读取 64 个任务 ID，再按任务加载快照。已完成的一次性任务，以及满足 [归档条件](../src/service/tg/stg_download/archive.rs) 的暂停或失败监听任务，可释放明细。冻结批次、历史扫描中间页、缺失回执等情况须保留可恢复状态。继续前重新验证历史，失败时保持停止，禁止用空摘要覆盖原始记录。

[#60](https://github.com/expary/TGdown/issues/60) 和 [#84](https://github.com/expary/TGdown/issues/84) 限制了下载页返回和渲染的数量。Chromium 模拟接口复测中，20、100、500 个任务的列表响应分别为 5,598、5,599、5,599 字节。后端 [detail](../src/service/tg/stg_download/queries.rs) 会先取得完整任务记录，已归档任务还要验完整快照，再由 [detail_page](../src/service/tg/stg_download/queries/detail_page.rs) 汇总并截取页面。后续评估冷查询时，应分开记录数据库读取量、服务端峰值、首屏耗时和响应字节数。

## 验证范围

[该提交的 CI](https://github.com/expary/TGdown/actions/runs/52124224239) 完成了 Rust、SQLite、Vue 和 Docker 媒体环境检查。本地隔离复跑了 257 项常规 Rust 测试、5 项独立场景、14 项媒体测试、前端回归和 26 项 Chromium 场景。控制请求丢失结果、二次上传错误、分组边界和嵌套目录检查使用临时测试副本，未纳入原提交的 CI。故障复现成功只说明观察到了上述现象。

在独立测试环境按[迁移与故障测试](TG_DOWNLOAD_MIGRATION.md#可执行验证)准备依赖。下面的命令运行仓库已有的检查和性能用例。记录每条命令的实际测试数量，筛选出 0 项时需核对用例名。

~~~sh
set -eu
python3 tests/check_tg_download_architecture.py
cargo test --locked --lib stg_download::checkpoint::tests -- --test-threads=1
cargo test --locked --lib account_publish::album::tests -- --test-threads=1
for n in 100 1000 5000; do
  TGDOWN_BENCH_RECORDS=$n cargo test --locked --lib profile_sqlite_receipt_writes -- --ignored --nocapture
done
TGDOWN_BENCH_RECORDS=100000 cargo test --locked --lib profile_sqlite_history -- --ignored --nocapture
cargo test --locked --lib profile_overlapping_history -- --ignored --nocapture
~~~
