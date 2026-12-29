# 单核 1 GiB 多任务配置

使用 [config/lowmem-multi.yaml](../config/lowmem-multi.yaml) 配合本版本后端。它允许三个任务推进，下载和上传共用两个文件传输名额，单个任务一次下载一个文件。创建任务时每文件默认四路下载分块，可选择 1–16；上传每文件仍最多两个并发分块。图片处理、文件复制、FFmpeg 和 FFprobe 共用一个媒体处理名额，网络等待不会占用这个名额。

有任务排队时，当前任务完成四个文件或发布组，或累计处理 128 MiB 后让出执行名额。单个大文件和完整的相册发布组会先完成；暂停、恢复及发布回执仍遵守原有持久化规则。排队任务很多时仍需等待正在处理的文件或整组发布完成。

仅在实际重新编码时把视频长边限制为 1920 像素，保留比例且不放大；原件和仅转封装的视频不缩放。编码使用单线程和八帧预读。重新编码可能改变质量和文件大小。需要保留原始视频时选择原件或直接转发。

## 沿用已有部署

先备份二进制、配置及数据库。保留原数据库 URI、JWT 密钥、工作目录、绑定地址和端口；不要用示例配置覆盖生产凭据。可把该示例的 `workers` 段合并进现有配置，并把同一 SQLite 连接池的 `max_connections` 设为 `4`。新参数默认不启用，现有配置不会自动切换到多任务资源限制。

也可以通过进程管理器提供 `environment=lowmem-multi`、`TGDOWN_DATABASE_URL` 和 `TGDOWN_JWT_SECRET`，加载完整示例。示例默认只监听 `127.0.0.1:5001`，应按实际访问方式配置反向代理。已有库保持 `TGDOWN_SQLITE_BOOTSTRAP=false`，仅首次创建空库时启用初始化。

构建时沿用[低内存部署指南](TG_LOWMEM.md#sqlite-部署)的命令，在其他机器完成编译。部署只运行一个后端实例，切换后检查页面、登录验证码及任务恢复。可在 systemd 中按需设置 `MemoryHigh=560M`、`MemoryMax=700M` 和 `MemorySwapMax=0`，给系统及代理留出空间；这些是部署限制，并非配置文件自动施加的限制。

SQLite 并发等待要求 SQLx 与 Telegram 会话使用相同的引擎及 `unlock_notify` 回调。本版本为默认 SQLite 功能启用了 `libsql-ffi/unlock_notify`，不要另外强制链接另一套回调实现。

## 验证范围

测试覆盖任务轮换后的暂停与恢复、相册回执、SQLite 并发写入，以及使用模拟 Telegram 分块的并发下载。媒体测试使用真实 FFmpeg。真实 Telegram 网络中的长期稳定性仍取决于账号限流、带宽和片源，隔离测试不代表这些条件。

在独立临时库中设置 `environment=lowmem-multi`、`TGDOWN_DATABASE_URL=sqlite::memory:` 和测试用 `TGDOWN_JWT_SECRET` 后，可逐个进程执行以下回归：

```sh
cargo test --locked --lib lowmem_multi_profile_limits_resources_independently -- --ignored --test-threads=1
cargo test --locked --lib sqlite_turn_rotation_preserves_pause_restart_and_exact_progress -- --ignored --test-threads=1
cargo test --locked --lib profile_multi_download -- --ignored --test-threads=1
```
