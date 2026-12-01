# CLAUDE.md

Guidance for Claude Code (and other coding agents) working in this repository.

## What hubness is

hubness is a self-hosted web hub for running coding agents on your own machine or server.
One browser UI (desktop and mobile) gives you chats with agents, projects and project
groups, a file explorer and editor, a git client, a terminal, named run commands with a
preview proxy, and a system page for the host (Docker, systemd, packages).

Supported agents (the "harness"): Claude Code, Codex (via ACP), OpenCode and Grok. The hub
launches their CLIs as child processes, normalizes their output into one event feed, and
relays permission requests to the UI.

The Rust server always requires its one account (created at the first visit from the hub's
own machine, or with `hubness user add`), also on loopback: a sandboxed agent shares the host
network. The TypeScript server has no authentication and is for development only. Both bind
to `127.0.0.1` by default. Never change defaults in a way that exposes the hub on a public
interface.

## Repository layout

pnpm workspace, TypeScript everywhere, ES modules, Node.js >= 24 (runs `.ts` directly via
type stripping — there is no server build step).

```
apps/server     Hono HTTP + SSE API, agent runtime, SQLite storage
apps/web        React 19 + Vite + Tailwind 4 single-page app
packages/shared Types shared by server and web (@hubness/shared)
crates/         Rust server, API client and terminal UI (Cargo workspace)
```

### Server (`apps/server/src`)

- `index.ts` — app entry: routes, static web build, graceful shutdown. `dev.ts` — dev runner
  that restarts the server on any change in `src`.
- `config.ts` — all `HUBNESS_*` env settings, data/hub directories, `childEnv()` (strips
  hub settings and secrets from child process environments).
- `routes/` — one Hono router per domain (`projects`, `sessions`, `files`, `git`,
  `kanban`, `environment`, `harness`, `system`); `http.ts` holds zod helpers.
- `db/` — `node:sqlite` (`DatabaseSync`) repositories; schema changes go through
  `db/migrations.ts` (append a new migration, never edit an applied one).
- `agents/` — one module per agent (`claude/`, `codex/`, `opencode/`, `grok/`) implementing
  `AgentModule` from `agents/types.ts`, registered in `agents/registry.ts`. The core talks
  to agents only through that interface: adding an agent is a new module plus one line in
  the registry. `acp.ts` is the shared Agent Client Protocol client, `kit.ts` shared helpers.
- `runtime.ts` — session turns, event persistence and broadcast; `bus.ts` — in-process
  pub/sub feeding SSE streams.
- `environments.ts` — where Run/Shell/agents execute: `local` or `sandbox` (bubblewrap).
  `workspaces/` — workspace providers (currently local only).
- `runs.ts`, `terminal.ts`, `preview.ts` — named run commands, interactive shells and the
  per-port preview proxy (`HUBNESS_PREVIEW_PORTS`).
  The proxy adds `packages/shared/assets/preview-inject.js` to previewed pages (console and
  errors → `/projects/:id/previews/:port/logs`, address bar, element picker);
  `HUBNESS_PREVIEW_INJECT=0` turns it off.
- `tailscale.ts` — a hub behind Tailscale Serve passes each preview port through it
  (`tailscale serve --https=<port>` while the preview runs; `HUBNESS_TAILSCALE`).
- `browser.ts` — the agent's own headless Chromium (CDP over `--remote-debugging-pipe`, one
  page per session, `HUBNESS_CHROME`, `HUBNESS_CHROME_ARGS`), driven by the hub MCP `preview_*` tools through
  `POST /sessions/:id/browser`; `localhost:<port>` of a project goes through its preview.
- `git*.ts` — git operations, credentials helper and provider (GitHub/GitLab…) logins.
  A host may have several logins, one its default; projects and groups pick theirs per host
  (`git-auth.ts` `resolveLogin`: project → group → default), and that login's author is
  written to the repository (`git.ts` `syncAuthor`). An agent gets a login only from a
  binding marked `agents` (`agentGitAccess`).
  `git-login-check.ts` asks a host's API who a stored login is (status, account, picture kept
  in the hub); `HUBNESS_GIT_API` puts every host's API under one address for tests.
- `voice.ts` — voice input: speech to text through a local whisper.cpp (built and its models
  downloaded into `<data>/whisper` as terminal jobs); the speech never leaves the host.
- `ssh.ts` — SSH connections (System → SSH): keys the hub holds, bound to projects / groups;
  an agent turn gets a private ssh-agent, an ssh config with an alias per connection and
  ssh/scp wrappers, and the connections' descriptions (prod / dev) in its context.
- `secrets.ts` — encrypted per-project secrets (`HUBNESS_SECRET_KEY` or `<data>/secret.key`).
- `manifest.ts` — project manifest `.hub/hub.yaml` (links, hosts, containers, units),
  shown in the UI and passed to the agent as context.
- `mcp/hub-mcp.ts` — stdio MCP server attached to agent sessions (`open_pane`, `preview_*`, and
  the hub's `hub_*` tools it forwards). `hub-tools.ts` (`hub-tools-spec.ts` lists them) lets an
  agent read the hub and change it: every change waits for an approval card with `hub` in the
  feed (`POST /sessions/:id/hub`, polled at `/sessions/:id/hub/:requestId`), whatever the
  permission mode. `hub-tools-admin.ts` holds the settings / skills / rules / projects /
  groups tools. The card shows what is written in full (`hub-text.ts`: the text or its diff,
  never a silent cut); "for this session" covers the same kind of change to the same target,
  never a card with fields or one marked `once`; a request expires with its turn; what the
  read tools show of other projects is masked (no server arguments, no URL query or userinfo).
- `project-mcp.ts` — MCP servers the hub keeps for projects and groups (encrypted values,
  bindings like SSH), handed to agent sessions per turn (RunContext `mcpServers`, stdio or
  http / sse) and described in their context; never written to the agents' own configs.
- `mcp-servers.ts`, `extensions.ts` — Harness → MCP (servers × agents, written to each agent's
  own config through `agents/mcp-config.ts`) and each agent's skills / rules / subagents /
  commands; every agent module declares its own paths (`agents/<kind>/extensions.ts`).
- `system/` — host monitoring and the "ask about this" flow for containers, units, packages.
- `version.ts` — the hub's version and the latest release (`HUBNESS_RELEASE_URL`,
  `HUBNESS_NO_UPDATE_CHECK`) for System → Overview; the Rust server (`version.rs`) also updates
  itself from the web by running `hubness update` from the installed binary (not a cargo build).
- `csrf.ts` — mutating `/api` requests require JSON or the `X-Hubness-Request` header.
- `proc.ts` — the one run-and-capture helper (`exec`/`execSync`, `childEnv()` by default), `which()`
  (skips lazy mise wrappers) and `shq`; `proc.rs` is the same in the Rust server.
- `host.ts` — DNS rebinding guard: `/api` and preview ports answer only to `localhost`, IP
  addresses, `HUBNESS_HOST`, `HUBNESS_ALLOWED_HOSTS` and the Tailscale Serve name.

### Web (`apps/web/src`)

- `main.tsx` — routes; `pages/` — top-level screens (chats, projects, groups, git,
  harness, system, settings); `components/` — UI building blocks.
- `lib/api.ts` and `lib/query.ts` — API client and TanStack Query hooks; `lib/stream.ts` — SSE.
- `i18n/` — `en.ts` (reference, built in) and one dictionary per language (`ru`, `uk`, `de`, `fr`,
  `es`, `it`, `pt`, `pl`, `tr`, `zh`, `ja`, `ko`), each loaded only when chosen (`index.ts`). Every
  user-facing string goes through i18n and must be added to every dictionary.
- Vite proxies `/api` to the server in dev; in production the server serves `apps/web/dist`.

### Rust (`crates/`)

The Rust server implements the whole `/api` of the TypeScript server. Both use the same
`HUBNESS_*` settings and the same SQLite file, so they can be switched on one data folder
(not run at the same time). Until the TypeScript server is retired, an API change goes into
both servers, backed by a contract test.

- `core` — API types (`hubness-core`), JSON shape identical to `packages/shared`.
- `server` — axum + rusqlite. `db/migrations.rs` must mirror `db/migrations.ts` exactly:
  a new migration is added to both servers. `README.md` lists the domains and deviations.
  `web.rs` serves the web app: `HUBNESS_WEB_DIST` when set, else the copy compiled in with
  the `embed-web` feature (`build.rs`, off by default, needs `pnpm build`), else `apps/web/dist`.
  hubness is single-user: one account (`users.rs`, `auth.rs`), set at the first sign-in —
  agents share the machine's harness configs, git logins and files, so per-user rights could
  not be enforced anyway. Don't add roles or per-user permissions.
- `client` — HTTP + SSE client of the API (`hubness-client`).
- `tui` — ratatui terminal UI on top of the client (`hubness-tui`).
- `hubness` — the one installed command: `serve` (foreground), `server start|stop|restart|
  status|logs|config|uninstall` (systemd user service, `src/service.rs`; unit and `hub.env`
  under `$XDG_CONFIG_HOME` (`src/hubenv.rs`), data under `$XDG_DATA_HOME/hubness`;
  `HUBNESS_SYSTEMCTL`/`_JOURNALCTL`/`_LOGINCTL` swap the tools for tests), `user`, `tui`,
  `webapp` (opens the web app; `HUBNESS_OPENER` swaps the opener), `update` (self-update from
  GitHub Releases, `src/update.rs`: installs only archives listed in a `SHA256SUMS` signed
  with the key in `minisign.pub`, built in; `HUBNESS_RELEASE_URL` points it at another release
  folder, also `file://`, `HUBNESS_RELEASE_PUBKEY` at another key), plus hidden `mcp` and `git-credential-helper` that the server
  starts from its own executable (`current_exe`). One build for every machine (feature
  `embed-web` compiles the web app in); a machine that only uses hubs elsewhere never starts
  one. TUI flags live in `hubness_tui::cli::Args`; saved hubs in `tui/src/hubs.rs`. The TUI
  follows the hub's version: on a remote hub of another version, with no hub service on this
  machine, it offers to switch to it (`hubness_tui::Outcome::FollowHub` → `update::follow_hub`,
  then the TUI starts again); the server is never changed for a TUI.
- `install.sh` (repo root) — POSIX `curl … | sh` installer of the GitHub Release archives
  (`--from-source`, `--version`, `--no-start`, `--uninstall`;
  `HUBNESS_RELEASE_URL` points it at another release folder for tests).
  `.github/workflows/release.yml` builds them on a `v*.*.*` tag and signs `SHA256SUMS` with
  the `MINISIGN_SECRET_KEY` secret (see `RELEASING.md`);
  `ci.yml` runs the checks below.
- `apps/server/test/contract.test.ts` — black-box HTTP tests every server must pass; they
  run against TS in `pnpm test` and against Rust with `pnpm test:contract:rust`.

## Commands

```sh
pnpm install
pnpm dev      # server (:8787, auto-restart) + Vite (:5173) in parallel
pnpm check    # tsc --noEmit for every package (server checks src and test)
pnpm test     # server tests (node:test)
pnpm build    # typecheck and build the web app
pnpm start    # production server, serves the built web app

cargo run -p hubness -- serve   # the Rust server (same port and data folder)
cargo run -p hubness -- tui     # terminal UI (asks for a hub; --url, HUBNESS_URL)
pnpm check:rust                 # cargo fmt --check, clippy -D warnings, cargo test
pnpm test:contract:rust         # contract tests against the Rust server
```

Run a single test file: `cd apps/server && node --test test/git.test.ts`.

Always run `pnpm check` and `pnpm test` before considering a change done; for changes in
`crates/` also `pnpm check:rust` and `pnpm test:contract:rust`.

## Conventions

- Code, identifiers, comments, commits and docs are in English.
- Server imports use explicit `.ts` extensions; only erasable TypeScript syntax (no enums,
  no namespaces, no parameter properties) because Node strips types at runtime.
- Validate request bodies with zod in routes; throw `HttpError` for client errors.
- Shared request/response types live in `packages/shared`, not duplicated in apps.
- Child processes get `childEnv()` — never leak `HUBNESS_*` values or secrets to agents.
- Agent output normalizers are covered by fixture tests (`test/fixtures/agents/*.jsonl`,
  `normalizers.test.ts` snapshot); update fixtures when changing an adapter.
- The web app has no test runner: keep logic worth testing in pure modules under
  `apps/web/src/lib` (no React, no `t()`) and test them from `apps/server/test/web-logic*.test.ts`.
  `preview-inject.js` is tested in `preview-inject.test.ts` (a `vm` context).
- A React effect without braces returns its expression: only state setters may be written
  that way (`web-logic.test.ts` checks it) — a returned Promise breaks the app on the next update.
- A layer floating over the page (dialog, sheet, menu, popover, tooltip, toast) carries the
  `ui-solid` class (opaque in the glass style) and, when `position: fixed`, renders through
  `<Layer>` from `components/ui.tsx` (a portal to `<body>`): a glass panel's backdrop-filter
  would otherwise trap it inside that panel.
- Content that comes from a previewed page (logs, picked elements) is untrusted: it reaches an
  agent only fenced and marked as page content.
- Local data lives in `.data/` (SQLite, logs, keys) and is git-ignored. Do not commit it.

## Git workflow

Git Flow: `main` holds releases, `develop` is the integration branch. Work happens on
`feature/<name>` branches from `develop`, merged back with `--no-ff`. Releases go through
`release/<version>`, hotfixes through `hotfix/<version>`. Commit messages follow
Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`, `chore:`, `refactor:`).
