# TGdown 前端维护指南

日常使用见[本地启动和操作入口](../qiluo_vue/README.zh-CN.md)。本文说明如何定位源码、排查请求问题和验证性能。维护既有页面时，以现有布局、文案、操作入口及表单行为为基准。

## 启动和环境

从仓库根目录进入前端目录，使用 [package.json](../qiluo_vue/package.json) 声明的 Node.js 和 pnpm 版本范围：

```bash
cd qiluo_vue
pnpm install --frozen-lockfile
cp -n .env.example .env.base.local
pnpm dev
```

- `pnpm dev` 以 `base` 模式启动 Vite，默认地址为 `http://127.0.0.1:4000/#/login`。端口被占用时以终端输出为准。已有本地配置时，`cp -n` 会跳过复制。
- [Vite 配置](../qiluo_vue/vite.config.ts)将开发环境的 `/api` 和 `/static` 转发到 `127.0.0.1:5001`。代理目标与浏览器请求前缀 `VITE_API_BASE_PATH` 分别配置。生产环境需要单独配置静态资源和 API 转发。
- `pnpm build:pro` 读取 `pro` 模式配置。构建前核对 `VITE_BASE_PATH`、`VITE_API_BASE_PATH` 和 `VITE_OUT_DIR`。所有 `VITE_*` 值都可能被浏览器读取，不能存放令牌、代理密码或 Telegram API Hash。

## 从页面找到代码

控制台登录和 Telegram 登录是两套流程。[管理端登录表单](../qiluo_vue/src/views/Login/components/LoginForm.vue)调用系统验证码和登录接口，登录后读取菜单与角色权限。[路由守卫](../qiluo_vue/src/permission.ts)负责刷新页面后重新注入动态路由，[路由映射](../qiluo_vue/src/utils/routerHelper.ts)负责匹配视图组件。菜单缺失时先检查角色授权和 `/sys/menu/all_router` 的返回值，再检查组件路径。

| 使用入口 | 页面 | 相关请求 |
| --- | --- | --- |
| 首页 → 分析页、工作台 | [分析页](../qiluo_vue/src/views/Dashboard/Analysis.vue)、[工作台](../qiluo_vue/src/views/Dashboard/Workplace.vue) | [本地 TG 统计](../qiluo_vue/src/api/dashboard/tg.ts) |
| 首页 → 分析页 → 服务器监控 | [ServerTrends](../qiluo_vue/src/views/Dashboard/components/ServerTrends.vue) | [服务器采样流](../qiluo_vue/src/api/serverinfo/index.ts) |
| 账号设置 → 应用设置 | [AppConfig](../qiluo_vue/src/views/Tg/AppConfig/AppConfig.vue) | [应用配置](../qiluo_vue/src/api/tgappconfig/index.ts) |
| 账号设置 → TG 账号 | [TgUser](../qiluo_vue/src/views/Tg/TgUser/TgUser.vue) | [账号](../qiluo_vue/src/api/tgaccount/index.ts)、[登录与群组](../qiluo_vue/src/api/tglogin/index.ts) |
| 账号设置 → 机器人 | [TgBot](../qiluo_vue/src/views/Tg/TgBot/TgBot.vue) | [Bot 会话](../qiluo_vue/src/api/tgbotchat/index.ts) |
| 账号设置 → 代理设置 | [Proxy](../qiluo_vue/src/views/Tg/Proxy/Proxy.vue) | [保存和测试](../qiluo_vue/src/api/tgproxy/index.ts) |
| 账号设置 → 本地设置 | [LocalTools](../qiluo_vue/src/views/Tg/AccountSettings/LocalTools.vue) | [本地组件检测和安装](../qiluo_vue/src/api/tglocal/index.ts) |
| 媒体下载 → 创建任务、刷新任务 | [Download](../qiluo_vue/src/views/Tg/Download/Download.vue) | [任务与记录](../qiluo_vue/src/api/tgdownload/index.ts) |
| 媒体下载 → 管理任务模板 | [DownloadTemplates](../qiluo_vue/src/views/Tg/DownloadTemplates/DownloadTemplates.vue) | [模板与关键词词库](../qiluo_vue/src/api/tgdownload/index.ts) |

首页通过现有的 TG 只读接口统计数据。个人账号和机器人分别读取 `/tg/account/list` 第一页的 3 条记录，卡片使用接口返回的 `total`。下载任务取自 `/tg/download/tasks`，模板取自 `/tg/download/templates`。工作台的最近任务每页显示 5 条，模板最多显示 5 个。媒体下载页的消息明细每页显示 10 条。运行中任务包括正在下载、监听和暂停中的任务，排队任务单独计入任务总数。

[首页数据加载逻辑](../qiluo_vue/src/views/Dashboard/useTgDashboard.ts)在进入页面、重新激活或切回浏览器标签时刷新。分析页有运行或排队任务时每 2 秒更新任务，有监听或暂停任务时每 5 秒更新，空闲或请求失败时每 15 秒重试。工作台和分析页共用相同的刷新策略。切走页面或标签不可见时均暂停更新。单个来源失败会保留该来源的上次结果，首次失败显示不可用，可手动重试。在 `qiluo_vue` 目录运行 `node scripts/tg-dashboard-regression.cjs` 可复测。

[前端路由](../qiluo_vue/src/store/modules/permission.ts)从服务端已授权的菜单中仅注册首页和 TG 下载。旧的系统管理、系统监控、测试和工具地址会跳转到可用首页。后端只返回保留的路由和授权，旧库中的其他记录不删除。顶栏的主题开关与登录页共用应用主题状态。

[账号设置](../qiluo_vue/src/views/Tg/AccountSettings/AccountSettings.vue)按当前分栏加载对应面板。切换分栏会更换组件，异步操作需处理组件卸载。下载和模板页沿用 `ContentWrap`、原有工具栏和 Element Plus 弹窗。排查显示问题时先核对当前页面的局部样式和组件属性，避免改动全局样式影响其他业务。

## 服务器监控和历史回看

管理员可在「账号设置 → 本地设置」检测、安装或更新 FFmpeg / FFprobe 和 Telegram Bot API，并启动、停止 TGdown 管理的本地 Bot API 服务。安装到应用目录的媒体组件会用于后续媒体处理。

CPU 占用率读左轴，网络收发和磁盘读写速率共用右轴。点击指标名称可以隐藏或恢复对应曲线，右轴会随可见曲线调整量程。默认开启的「平滑」对相邻数据加权，只影响曲线形状。悬停时显示该时间点的采样值或分钟均值，峰值取自所选时段的原始采样。

[资源圆盘](../qiluo_vue/src/views/Dashboard/components/ResourceGauges.vue)在宽屏上位于曲线右侧，在窄屏上移到图表下方。CPU 圆盘显示占用率和系统报告的核心、线程数。内存和存储显示已用量和总量，悬停可查看可用量。存储按挂载卷汇总，已用量为总量减去服务可用空间，包含系统保留空间。历史回看时圆盘跟随所选时段的最后一条记录，分钟汇总保留该分钟末次采样的容量。

切换 5 分钟、30 分钟、1 小时、6 小时或 24 小时查看趋势。「历史回看」会固定当前画面，拖动时间轴或点击左右箭头可以浏览更早的记录。所选时长覆盖全部记录时，页面会提示「已显示全部记录」。点击「回到实时」可以跟上最新采样。

[后端采样器](../src/service/sys/s_sys_server_info/trends.rs)每 2 秒记录一次整机 CPU、内存、存储、非回环网卡的收发速率和磁盘读写速率。速率根据同一设备两次计数的差值和实际间隔计算。旧记录中缺失的指标或系统无法提供的读数显示为「—」，空闲设备的实测零速率显示为「0 B/s」。

最近 30 分钟可以查看明细，较早的时段按分钟汇总，最多回看 24 小时。每 5 次采样批量写入一次，正常关闭会写入剩余记录。服务进程需要能写入工作目录下的 `data/server-trends/`，容器部署时可持久化该目录。服务重启或采样中断会在曲线上留下间隔。

`GET /api/sys/serverinfo/server_update?trends=true` 沿用服务器监控权限，首次连接和重连会发送历史快照，之后增量更新。旧版服务只能显示最近 5 分钟的实时数据。运行 `node scripts/server-trends-regression.cjs` 可在 `qiluo_vue` 目录下检查时段边界、平滑处理和历史合并。

## 请求、表格与弹窗

[统一请求封装](../qiluo_vue/src/axios/index.ts)返回后端响应对象。分页列表通常读取 `res.data.list` 和 `res.data.total`，群组等接口直接读取 `res.data`。以每个 API 模块声明为准。[Axios 服务](../qiluo_vue/src/axios/service.ts)默认超时 10 秒，群组读取、代理测试和 Bot 会话同步等按接口单独设置。排查重复请求时同时比较路径和参数：TG 与 Bot 列表路径相同，`account_type` 不同，必须保留两次读取。

- **通用表格**：[useTable](../qiluo_vue/src/hooks/web/useTable.ts)统一监听页码和每页条数。修改分页后再手动调用 `getList()` 可能引发重复读取。加载失败保留上一次列表和总数，错误记录在 `tableState.loadError`，后续成功才清除。只有最新请求能更新列表和结束加载。删除锁从确认阶段开始，删除最后一页的最后一条记录时回到有效页。
- **动态列**：[Table](../qiluo_vue/src/components/Table/src/Table.vue)对合并配置使用浅层引用，并单独跟踪列变化。通过 `setProps`、`setColumn`、`addColumn` 和 `delColumn` 更新列时，检查嵌套列、显示状态和排序是否随之刷新。
- **账号和配置**：连接测试使用当前草稿，编辑时不要用后端的掩码或是否已设置标志覆盖实际凭据。手机号与二维码登录是多步操作，切换账号、关闭弹窗或卸载后，应忽略旧挑战结果并停止相关轮询。
- **模板**：编辑和复制使用独立数据，取消不能改写原列表中的数组和规则。更新模板字段时同步核对默认值、旧版规则映射、创建任务参数和服务端执行逻辑。模板列表加载失败通过现有通知提示，用“刷新”重新读取。

## 账号资料和会话同步

- **TG 账号**：列表优先显示 Telegram 姓名，姓名为空时依次使用 @用户名、TG 用户编号。登录成功时保存资料；已登录的旧账号在打开账号页时补齐。搜索同时匹配显示名和本地别名，更新资料不会改写备注或最近登录时间。账号列表的 `name` 和任务的 `account_name` 使用相同的显示名。`local_name` 仅用于编辑本地别名。新建个人账号不再生成时间戳名称。启动时只清除符合旧自动命名格式的个人账号别名，保留自定义别名和机器人名称。没有资料或别名时显示账号状态和 ID 末六位。
- **查看群组 → 重新同步**：账号页、下载页和模板页共用 `GET /tg/login/groups?id=…`。首次成功读取后按账号保存，空列表也有效。以后默认读数据库；加入或退出群组后，点击「重新同步」传入 `refresh=true`。成功后整体替换，失败保留上次结果。删除账号或换绑其他 Telegram 用户会清理原缓存。
- **个人群组头像**：群组列表只含头像编号，图片单独缓存。弹窗只为可见区域及附近几行请求图片；没有头像时显示首字。群组和头像编号使用字符串传输，避免大整数精度损失。
- **机器人 → 查看会话 → 立即同步**：获取近期更新并重新核验已知会话的权限和成员数。缺少群组或频道时，点工具栏「?」查看说明，或通过 @用户名、负数 Chat ID 手动添加。同步或添加成功后重新获取该机器人的会话头像。未设置头像或暂时读取失败时显示首字。机器人编辑时 Token 留空表示不更换。

## 代理设置：先看服务器能否直连

进入「账号设置 → 代理设置」时，页面并行读取配置并请求一次 `POST /tg/proxy/test_direct`。顶部「本机直连 Telegram」指运行 TGdown 的服务器。检测跳过应用代理和环境代理，不传代理参数、账号会话或 Bot Token，不写配置或历史；点击「重新检测」会保留表单草稿。没有定时轮询，同时发起的检测共享一轮结果。

| 项目 | 检测范围 |
| --- | --- |
| 个人账号 | 直连新账号默认数据中心的 IPv4 地址，检查首次 MTProto 响应。不能据此判断所有数据中心可达或账号已登录。 |
| 机器人 | 通过 HTTPS 请求 Telegram Bot API 官方入口，不检查具体机器人的授权和群组权限。 |

两项并行，每项最多等待 5 秒。成功时显示本次请求耗时；「连接超时」或「直连失败」只针对对应入口。「检测未完成」表示页面没有拿到完整结果，可重试。下方「测试草稿」和「测试已保存配置」通过 SOCKS5 访问 Cloudflare 检查代理出口，只有后者更新检测记录。

## 下载页数据流

1. 已登录时直接打开 `/#/tg-download/download?template_id=<模板ID>`。页面并发读取 TG 账号、Bot 账号、模板和任务。初始化成功后，创建弹窗复用这次读取的账号和模板，回溯数量、顺序、监听和上传方式由模板控制。创建时只选择模板、来源和所需的发送身份及目标。已建任务会[自动跟随模板](TELEGRAM_TRANSFERS.md#已建任务跟随模板)。手动重新打开弹窗会刷新依赖列表。
2. 来源和上传账号相同时，合并当前弹窗内未完成的群组请求。头像键包含账号、群组 ID、会话类型和头像编号。成功和失败都会移除对应的在途请求；新弹窗不会复用旧弹窗尚未完成的请求。只有当前选择有效时才写回结果。
3. 任务列表只在浏览器标签可见、下载页处于激活状态时每 5 秒刷新。切到后台或进入 KeepAlive 缓存时停表；返回时立即检查，已有请求在途就跳过，卸载时移除定时器和监听。此处刷新的是页面状态，后端监听新媒体不受影响。“刷新任务”只更新任务列表，账号、模板和任务的错误各自清除。
4. 在所有任务中匹配任务 ID、账号 ID 或名称、群 ID、会话类型、状态及中文名称、任务模式、模板名和当前文件名。输入后回到第一页。每次取 20 张卡片，删除末行后服务端自动退回最后一页。关闭详情会释放明细、关联数据和筛选条件。切换任务时丢弃旧响应。

### 进度看板

详情中的圆环显示整个任务的下载、上传、预览或转发进度。相册筛选只影响明细表。上传时蓝色进度包含正在传输和等待回执的文件，已确认部分显示为绿色。全组传完后先显示“等待确认”，收到有效回执再显示完成。每条消息的状态栏独立跟踪下载、FFmpeg 处理、上传和回执。任务列表保留紧凑的横向进度条。

### 列表和详情的分页接口

- `GET /api/tg/download/tasks?view=download&page=1` 返回 `list`、`total` 和有效 `page`。`keyword` 在分页前过滤，服务端按当前资料批量解析账号名，同时兼容 `account_ids` 指定的账号列表。传 `selected_task_id` 后，打开的任务离开当前页时额外返回一条 `selected` 摘要。摘要仅保留卡片字段和发布模式、预览开关。没有 `view` 时保留完整列表。
- `GET /api/tg/download/tasks/detail?task_id=1&page=1&album_page=1&reply_page=1` 分别给消息、相册和回复分页，每页最多 10 条。`grouped_id` 精确筛选相册，`reply_to_message_id` 查询目标消息及直接回复，两者互斥。ID 使用十进制字符串，勿将相册或任务 ID 转成 JS 数字。只传 `task_id` 时保留旧版完整详情。
- `total` 是任务全部记录数，`matched` 是当前筛选命中数。`delivery` 的回执、预览、失败、待核对和重新上传计数按完整任务计算。`album_total` 不含单项组，`album_sizes` 和 `reply_targets` 也核对当前页之外的记录。相册按条数降序排列，同数保持首次出现顺序。归档任务仍按需读取并验证完整数据库快照，分页主要减少响应体和浏览器开销。
- 可见时轮询只刷新卡片和详情摘要。`record_version` 变化或明细加载失败时再取当前页。新摘要先更新状态和传输进度，旧明细请求不能覆盖终态。列表请求失败时隐藏旧速度、活动文件数和预计时间，保留累计值。明细请求失败会标出未刷新并提供重试入口。旧版后端未提供页码时界面使用本地分页。

### 任务进度看板

- 打开「转发记录」或「下载记录」后，页面分别请求会话资源和任务明细。来源账号读取来源群或频道，发布账号读取目标群或频道。两张卡片分别汇总该账号可见的照片、视频和文件，包含任务开始前的内容。仅下载任务只展示来源。Bot 无法读取目标历史，统计失败时显示「—」和原因。
- `GET /api/tg/download/tasks/resources` 接收 `task_id` 和可选的 `refresh=true`。返回 `source_counts`（来源）、`counts`（发布目标，仅下载时为来源）、两侧的会话名称、内容保护、错误原因、目标发言限制、跨账号直接转发能力及查询时间。查询不改变任务状态或监听游标，暂停时也能点「刷新资源」。
- 两端的 Telegram 请求并行执行，每端最多等待 9 秒。汇总计数全为零或不完整时，分别查询三类媒体的搜索总数。全部确认后才显示 0，估算值标注「约」。成功结果缓存 60 秒，失败结果缓存 15 秒。手动刷新可立即重查，3 秒内的连续手动请求会合并。
- 转发进度按已收到目标回执的源消息数除以本任务匹配数计算。持续监听时，进度会随新消息变化。空任务不计算百分比。来源和目标的资源总数均不作转发进度的分母。
- 原样转发优先按消息 ID 发送。来源群、频道或单条消息限制直接转发，目标开启内容保护，或发布账号无法直接引用来源时，来源账号会尝试读取媒体文件，发布账号再将其上传到目标会话。重新上传会保留原文件名和说明文字，但不保留原转发标记。Telegram 拒绝读取文件或目标不允许发布时，任务停止并显示原因。纯文字仅支持直接转发。网络超时或回执不明确不会触发第二次发送。
- 同一相册使用相同传输方式，完成该组下载、上传并取得回执后，清理任务专属的临时文件，再处理下一组。选择按单条消息分组时逐条处理。记录以 `forward_via_upload` 保存选定的方式，媒体下载和重新上传进度只统计需传输文件的记录。大文件传输中可查看当前文件的字节、速度与剩余时间，文件传完后才会计入已下载条数。
- 上次任务因来源限制在扫描前停止时，打开「转发记录」并点击「重试」，核对目标后选择「确认继续」。任务会按原有筛选和回溯范围重新扫描。若已有发送记录，在继续前先核对回执，避免重复发送。
- 下载进度计入已去重的文件，已下载数量单独列出。上传进度按确认回执统计，视频预览独立计数。文件的字节进度达到 100% 后仍可能需要等待 Telegram 确认。
- 明细每页展示 10 条。翻页、按相册或回复链筛选都不改变任务统计。

## 首屏与构建

[UnoCSS 配置](../qiluo_vue/uno.config.ts)按源码中使用的图标生成样式。服务端菜单和动态生成的图标由[离线图标清单](../qiluo_vue/src/components/Icon/src/shellIcons.ts)补充。增加菜单或更换图标后请运行 `pnpm check:icons dist`，同时检查浅色和暗色主题。验证脚本会检查入口图标、动态菜单图标及是否意外打包完整图标库。

需要复测离线拆分时，使用 `VITE_USE_ONLINE_ICON=false` 和 `VITE_USE_CSS_SPLIT=true`。检查登录浅色与深色主题、语言图标，再检查登录后的动态菜单。在线图标模式和关闭 CSS 拆分时的资源请求会有所不同。

运行 [验证步骤](TG_FRONTEND_UI_VALIDATION.md) 中的回归、编译、类型、规范和构建检查。首屏体积口径、模板直达请求明细见[性能对照](TG_FRONTEND_EXPERIENCE.md)。[历史审查记录](TG_FRONTEND_AUDIT.md)仅描述当时的代码和测试范围。
