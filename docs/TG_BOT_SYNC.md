# Bot 会话同步与升级

一次同步最多读取十页，每页 100 条。只有当前页的会话元数据全部写入数据库，下一次请求才带上更大的 `offset`。Telegram 在收到这个请求时确认上一页。最后一页可能在下次同步时重读，数据库按机器人与群号去重。第十页正好满时界面提示可能还有后续更新，可再次同步。翻页失败时已保存的会话仍可见，重新同步会再核验它们。配置了 Webhook 的 Bot 不能同时使用此轮询功能。

不同机器人可以加入同一个群。同步和手动添加共用 `(bot_id, chat_id)` 唯一键，写入前锁定所属账号并重新确认账号存在，删除账号以相同顺序锁定。所有 HTTP 请求在事务外执行。每次同步只对每个会话核验一次权限。没有更新时，已保存的群组或频道通过 `getChat` 刷新名称。Telegram 明确返回退群、移除或不再是成员时会清空管理员权限并阻止选作新任务的主目标或预览目标。临时失败保留上次结果，重新加入后需重新同步。

`membership` 表示上次确认的身份。`permission_fresh` 表示该身份是否已在本次权限查询中核验。`member_count_state` 的 `fresh`、`stale`、`unknown` 分别表示本次有效、历史值和未知。首次失败与有效的零人数可区分。老数据的非零人数保留为历史值，旧的零值无法区分失败与真实零，标为未知。

## 升级前核对

建议保留数据库备份。首次启动会补列，合并同一机器人的重复会话，保留最近的有效核验数据及最新群名，然后建立唯一索引。以下只读查询可以在升级前后复核。历史孤立行不自动删除，先按账号备份或恢复记录，确认不再需要后可按会话行 ID 移除。切勿按群号批量删除其他机器人的会话。

~~~sql
SELECT bot_id, chat_id, COUNT(*) AS copies FROM tg_bot_chat
GROUP BY bot_id, chat_id HAVING COUNT(*) > 1;

SELECT c.id, c.bot_id, c.chat_id, c.title, c.last_sync_at FROM tg_bot_chat c
LEFT JOIN tg_account a ON a.id=c.bot_id AND a.account_type='bot'
WHERE a.id IS NULL;
~~~

在仓库根目录运行 `cargo test --locked --lib bot_chat`。测试使用内存 SQLite 和回环模拟 API，覆盖迁移重复执行、临时故障、发送更高 offset 前写入失败、并发添加和删除、离群和重新加入。无需真实账号。
