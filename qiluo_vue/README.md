# TGdown frontend

This Vue 3 + TypeScript + Vite client uses the Rust API in this repository. Sign in to the administration console first. Telegram accounts, bots, application settings and proxies are managed under Account Settings. The download page links to template management.

## Local development

Use Node.js 22.12 or later and pnpm 8.15.9. The [package manifest](package.json) pins pnpm and declares the runtime needed by Commitlint. Run the following commands in this directory.

```bash
pnpm install --frozen-lockfile
cp -n .env.example .env.base.local
pnpm dev
```

Open [the login page](http://127.0.0.1:4000/#/login). The development server uses Vite's `base` mode. By default [Vite](vite.config.ts) proxies `/api` and `/static` to `127.0.0.1:5001`. Keep existing local settings when copying [the example](.env.example). Values prefixed with `VITE_` are public in the browser.

## Checks and builds

- `pnpm check:tg` and `pnpm check:table` run local regression tests with simulated data.
- `pnpm check:tg:compile` compiles the TG views and API modules with shared dependencies externalized.
- `pnpm ts:check` checks frontend types. `pnpm lint:check` runs ESLint without automatic fixes. Neither starting Vite nor building runs these checks.
- `pnpm build:pro` uses `pro` mode and outputs to `VITE_OUT_DIR` (default `dist`).

For an isolated build with offline icons and CSS splitting enabled, use the same output directory for both commands:

```bash
pnpm build:pro --outDir data/local-check
pnpm check:icons data/local-check
```

`check:icons` defaults to `dist`. It checks that the login icons load at startup and that the icons used by pages and database menus are available offline.

See the [Chinese quick start](README.zh-CN.md), [maintenance guide](../docs/TG_FRONTEND_GUIDE.md), [performance measurements](../docs/TG_FRONTEND_EXPERIENCE.md), [validation steps](../docs/TG_FRONTEND_UI_VALIDATION.md) and [earlier audit](../docs/TG_FRONTEND_AUDIT.md).
