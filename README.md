# TGdown

[中文说明](README.zh-CN.md) · [Frontend guide](qiluo_vue/README.md) · [Single-core deployment](docs/TG_LOWMEM.md) · [Developer guide](doc.md)

TGdown is a Rust and Vue 3 dashboard for Telegram accounts, bots, media downloads and publishing workflows. The dashboard and workplace read account, task and template data from the local API. The header includes a persistent light and dark theme switch.

## Build and run locally

Use Rust, pkg-config, system SQLite development libraries, Node.js 22.12 or later and pnpm 8.15.9. Install FFmpeg and ffprobe for video processing and pre-upload validation of JPEG, audio and video files. Run these commands at the repository root.

~~~sh
mkdir -p data/web data/static data/upload data/log
cargo build --locked --release --bin qiluo
cd qiluo_vue
pnpm install --frozen-lockfile
cp -n .env.example .env.pro.local
pnpm build:pro
pnpm check:icons dist
cp -a dist/. ../data/web/
cd ..
./target/release/qiluo
~~~

Open the [local dashboard](http://127.0.0.1:5001/). The development profile initializes an empty SQLite database on first use. Keep setup private until you have changed the initial administrator password and configured a unique JWT secret. For an existing installation, preserve its database, signing key, sessions and media directories. Only use initialization SQL on a fresh database.

## Small servers

Build on a compatible machine and deploy the binary, configuration and web assets together. The [low-memory profile](config/lowmem.yaml) uses a single connection pool, standard output logging and a bounded in-memory captcha store. It expects an initialized database and a signing key in the environment. See the [deployment guide](docs/TG_LOWMEM.md) for settings, rollback and optional [UPX packaging](scripts/pack-upx.sh).

The server retains authentication, role checks, personal settings, server metrics and Telegram features. Generic administration editors, code generation, mail, background queues and demo pages have been removed. Upgrades leave existing tables and permissions in place.

## Verification

~~~sh
cargo test --locked
python3 tests/tg_sqlite_restart.py target/release/qiluo qiluo_vue/dist
~~~

The restart test uses a temporary database. See [frontend checks](qiluo_vue/README.md), [transfer recovery](docs/TELEGRAM_TRANSFERS.md), [workflow tests](docs/TG_FULL_AUDIT.md) and [runtime measurements](docs/TG_RUNTIME_AUDIT.md).

Based on QiLuo. See the [backend license](LICENSE) and [frontend license](qiluo_vue/LICENSE).
