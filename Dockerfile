ARG RUST_IMAGE=docker.1ms.run/rust:alpine
ARG ALPINE_IMAGE=docker.1ms.run/alpine:latest

# 构建阶段
FROM $RUST_IMAGE AS builder

# 安装构建依赖
RUN apk add --no-cache \
    musl-dev \
    openssl-dev \
    sqlite-dev \
    pkgconfig \
    perl \
    make

WORKDIR /app

COPY . .

# 安装 MUSL 目标并构建
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-feature=-crt-static"
RUN rustup target add x86_64-unknown-linux-musl && \
    cargo build --release --locked --target x86_64-unknown-linux-musl

# 剥离调试符号
RUN strip target/x86_64-unknown-linux-musl/release/qiluo

# 检查二进制大小
RUN ls -lh target/x86_64-unknown-linux-musl/release/qiluo

# 运行时阶段
FROM $ALPINE_IMAGE AS media-runtime

# 在单层中完成所有设置
RUN apk add --no-cache ca-certificates sqlite-libs libgcc ffmpeg && \
    addgroup -S qiluo && adduser -S qiluo -G qiluo && \
    mkdir -p /app/data && \
    chown -R qiluo:qiluo /app

WORKDIR /app

# 在实际应用用户下检查视频探测、H.264、封面抽取，测试不依赖网络或 TG 账号。
USER qiluo
RUN set -eu; \
    dir="$(mktemp -d)"; trap 'rm -rf "$dir"' EXIT; \
    ffprobe -version >/dev/null; ffmpeg -version >/dev/null; \
    ffmpeg -loglevel error -nostdin -f lavfi -i color=blue:s=96x64:r=6:d=1 \
      -c:v libx264 -threads 1 -pix_fmt yuv420p "$dir/video.mp4"; \
    test "$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name \
      -of default=nw=1:nk=1 "$dir/video.mp4")" = h264; \
    ffmpeg -loglevel error -nostdin -i "$dir/video.mp4" -frames:v 1 -threads 1 "$dir/cover.jpg"; \
    test -s "$dir/cover.jpg"

FROM media-runtime AS runtime
# 复制二进制文件并立即设置权限（避免额外层）
COPY --from=builder --chown=qiluo:qiluo /app/target/x86_64-unknown-linux-musl/release/qiluo .
COPY --from=builder /app/config/development.yaml /app/config/lowmem.yaml ./config/

# 暴露端口
EXPOSE 5001

CMD ["./qiluo"]
