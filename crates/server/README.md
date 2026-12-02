# hubness-server (Rust)

Rust implementation of the hubness server, a port of `apps/server` covering its whole
`/api`. It reads the same `HUBNESS_*` settings and the same SQLite database, so the two
servers can be switched on one data folder.

```sh
cargo run -p hubness -- serve       # http://127.0.0.1:8787, data in ./.data
cargo run -p hubness -- mcp         # the hub MCP server (agents get it automatically)
cargo build --release -p hubness --features embed-web   # with the web app inside (pnpm build first)
pnpm test:contract:rust            # apps/server/test/contract.test.ts against this server
```

## Web app

The server serves the web app next to `/api`, with the SPA fallback to `index.html`. It
takes the folder in `HUBNESS_WEB_DIST` when that is set; otherwise the copy compiled into
the binary with the `embed-web` feature (`build.rs` embeds `apps/web/dist`, or
`HUBNESS_EMBED_WEB_DIST` at build time, and fails with instructions when it is missing);
otherwise `apps/web/dist` relative to the current folder, when it exists. The feature is off
by default so `cargo build` and `cargo test` need no web build; release builds (and `install.sh --from-source`) turn it on.

## Remote access

hubness is single-user: one account (username + password, argon2id), and sign-in is always
required. Until the account exists the hub listens on 127.0.0.1 and answers nothing but
health and `/api/auth/*`: the web app asks for the account, which is accepted only from the
hub's own machine (or made with `hubness user add`). There is no open mode, even on loopback:
a sandboxed agent shares the host network, and an API that trusts loopback would let it
change hub settings, including its own project's environment.
To reach the hub from another machine:

```sh
hubness user add alice          # password from a hidden prompt (or stdin when not a TTY)
HUBNESS_HOST=0.0.0.0 hubness serve
# or, for the service: hubness server config host 0.0.0.0 && hubness server restart
```

The hub refuses a non-loopback `HUBNESS_HOST` while it has no account. Once the account
exists every `/api` request and every preview port needs a session: `POST /api/auth/login`
`{username, password}` returns `{token, user}` for API clients (`Authorization: Bearer`;
the TUI asks on start and keeps the token per hub URL in `~/.config/hubness/tui.json`,
mode 0600) and sets an HttpOnly `SameSite=Lax` cookie for browsers. Failed sign-ins back
off per username and address: after five, further attempts are checked one at a time after
a pause and a wrong password gets 429 — the right one still signs in (behind a proxy every
client has one address, so a lock-out would keep the owner out too); two passwords are
checked at a time. Settings → Account (web and TUI) shows the account and signs out; the password is changed only
on the hub machine: `hubness user add|passwd|show` works on the data folder (`HUBNESS_DATA_DIR`,
also while the hub runs), and `passwd` signs the account out everywhere. Without an account, a request from this machine addressed to a host name
other than `localhost`, an IP address, `HUBNESS_HOST` or one of `HUBNESS_ALLOWED_HOSTS` is
refused (DNS rebinding: a rebound page must not claim the first-run setup) — all but
`/api/health` and `/api/auth/status`; a request that came through a proxy (Tailscale Serve)
is never the first-run setup and is told to create the account on the hub's machine; the TypeScript
server always checks the host name. A password change ends the account's other sessions.
Migration v7 keeps only the first account of hubs that had several. The hub MCP server of an agent session
calls it back with a random token of that session from its environment; the token opens only
that session's `POST /api/sessions/<id>/{pane,browser,hub}` and `GET /api/sessions/<id>/hub/{tools,<request id>}`,
never the rest of the API (nor the approvals: the agent can't answer its own hub change).

The hub speaks plain HTTP — across untrusted networks put it behind an HTTPS reverse proxy
(Caddy, nginx) or a VPN (Tailscale, WireGuard). The TypeScript server has no sign-in and
stays loopback-only (it only shares the `users` / `auth_sessions` tables through migration
v4): it is a development server, and its sandbox does not keep an agent away from the hub API.

## Rules while both servers exist

- An API change goes into both servers, with a contract test that passes against both
  (`apps/server/test/contract.test.ts`).
- JSON shapes come from `hubness-core`, which mirrors `packages/shared`.
- `src/db/migrations.rs` mirrors `apps/server/src/db/migrations.ts` step by step. A new
  migration is added to both servers with the same version number.
- Child processes must get the equivalent of `childEnv()` (no `HUBNESS_*`, no secrets).

## Status

| Area | Routes | State |
| --- | --- | --- |
| Core | `GET /health`, CSRF guard, `{error}` responses, web app + SPA fallback | done |
| Auth | accounts: `/auth/status`, `/auth/login`, `/auth/setup`, `/auth/logout` (one account; the password only through the CLI); `hubness user add|passwd|show` — Rust only | done |
| Database | open, WAL, migrations v1–v4 | done |
| Projects | `GET /projects`, `GET /projects/discover`, `POST /projects/import`, `PATCH /projects/:id`, `DELETE /projects/:id` | done (incl. `?files=1&confirm=` with the TS safety checks) |
| Settings | `GET /settings`, `PUT /settings` | done |
| Groups | `GET/POST /groups`, `GET/PATCH/DELETE /groups/:id` (local symlink workspace) | done |
| Manifest | `GET/POST /projects/:id/manifest`, manifest section of the agent context | done |
| Projects | `GET /projects/:id` (repo info, provider links, languages), `POST /projects/new-repo`, `GET /groups/:id/context`, background repo-meta refresh on `GET /projects` | done |
| Projects | `POST /projects/clone` (a terminal job with the stored host login; the project appears after a successful clone) | done |
| Git logins | `GET/POST /git-logins`, `GET/PATCH/DELETE /git-logins/:id`, `…/check`, `…/avatar`, `POST /git-logins/gh-login`, `GET/PUT /projects/:id/git-logins` and `/groups/:id/git-logins` (several logins per host, used only where a project or group picked one; same encrypted rows as TS), credential helper `hubness git-credential-helper` for fetch/pull/push/clone, agent access through `GIT_CONFIG_*` for bindings marked `agents`, the bound login's commit author written to the repository | done |
| Sessions | list, create (no prompt), detail, patch, delete, archive/restore, empty archive, events, pane, stop, `GET /sessions/:id/stream`, `GET /stream` | done |
| Runtime | messages, prompt on create, approvals, stop, title from the first message, run logs, restart recovery | done |
| Sandbox | bubblewrap wrap for project/group agent runs (same hidden paths as TS) | done |
| Sessions | attachments (upload, serve, images to the model), project suggestion, Inbox → project conversion | done |
| Sessions | pane file and diff (`/sessions/:id/file`, `/sessions/:id/diff`) | done |
| Agents | Claude Code (stream-json, approvals, limits) | done |
| Agents | Codex, OpenCode and Grok over ACP (load/resume, models, modes, client-side policy, provider retries) | done |
| MCP | `hubness mcp`: the hub MCP server (`open_pane`, `close_pane`) attached to every agent session | done |
| Hub tools | `hub_*` tools of `hubness mcp` (`hub_tools.rs`, the agents / settings / skills / rules / projects / groups part in `hub_tools/admin.rs`): `GET /sessions/:id/hub/tools`, `POST /sessions/:id/hub`, `GET /sessions/:id/hub/:requestId`; a change asks in the feed (approval with `hub`: `details` hold what is written in full or its diff, texts in `hub_tools/text.rs`), `remember` allows that kind of change to the same target for the session (never with `fields` or `once`), a request expires with its turn | done |
| Context | system prompt: hub instructions, project, group, manifest | done |
| Secrets | `/projects/:id/secrets` (same AES-256-GCM format and keys), passing them to agents | done |
| Files | tree, read/write (conflict-safe), create/rename/delete, file list, browse, search (ripgrep + fallback), `/watch` SSE (inotify) | done |
| Git | `/projects/:id/git/*`: status, diff, branches, log, show, stashes, every `POST /git/:op` operation | done |
| Environment | run commands (`/projects/:id/runs…`: CRUD, suggestions, start/stop, port detection), project and group shells, `GET/PUT /projects/:id/environment`, `…/environment/container/remove` (local, sandbox, docker) | done |
| Jobs | terminal jobs on a pty (`openpty`), `GET /jobs/:id/stream`, `POST /jobs/:id/input`, `POST /jobs/:id/kill` | done |
| Preview | `POST /projects/:id/preview`, per-port proxy (`HUBNESS_PREVIEW_PORTS`, HTTP + upgrades) | done |
| Kanban | cards CRUD, start an agent from a card, card → review after the turn | done |
| Harness | `/agents`, `/agents/:kind/models`, `/harness`, `/harness/agents`, `/harness/:kind` (versions, latest checks, auth, limits, models), default model, provider account ops | done |
| Harness | `POST /harness/:kind/actions/:action` (only actions from the harness's own list, as terminal jobs) | done |
| Harness | `/harness/mcp` (MCP servers × agents from the agents' own configs: add, connect, disconnect, delete; TOML edited with `toml_edit`), `/harness/mcp/catalog` (the MCP Registry, proxied and normalized, `catalog.rs`), `/harness/skills…` (skills × agents: view, copy, create, import from git, remove into the hub trash, `skills.rs`), `/harness/extensions`, `/harness/:kind/extensions`, `/harness/:kind/rules`, `/harness/:kind/file` (`extensions/`) | done |
| Voice | `GET/PUT /voice`, `POST /voice/install` and `POST /voice/models/:id` (terminal jobs: whisper.cpp build, model download), `DELETE /voice/models/:id`, `POST /voice/transcribe` (local whisper-cli + ffmpeg) | done |
| SSH | `GET/POST /ssh`, `PATCH/DELETE /ssh/:id`, `POST /ssh/:id/test` (pins host keys), `GET/PUT /projects/:id/ssh` and `/groups/:id/ssh`; keys via `ssh-keygen`, private key encrypted like secrets; agent turns get an ssh-agent, an ssh config with aliases and wrappers (`ssh.rs`) | done |
| MCP for projects | `GET/POST /mcp-servers`, `PATCH/DELETE /mcp-servers/:id`, `GET/PUT /projects/:id/mcp-servers` and `/groups/:id/mcp-servers` (`project_mcp.rs`): servers the hub keeps with their values encrypted, handed to agent turns there (stdio, http, sse); `hub_mcp_*` tools add them with values asked on the approval card (`fields` → `values`) | done |
| Preview helper and agent browser | the preview proxy injects `preview-inject.js` and serves `/__hubness/*`; `GET/DELETE /projects/:id/previews/:port/logs`; `POST /sessions/:id/browser` drives a headless Chromium over a CDP pipe (`browser.rs`); `hubness mcp` has the `preview_*` tools. The headless page gets a service cookie for the preview port only | done |
| System | `/system/*`: platform, overview (CPU, memory, disks, GPUs, sensors), Docker containers/networks/volumes (logs, actions, safe removal), systemd units (launchd on macOS), package managers and pacman package info; `POST /ask` | done |

Session events are passed through as JSON (`HubEvent` is
not typed in Rust yet); `serde_json` keeps key order and exact floats so the output is
byte-identical to the TS server.

System commands run without a shell, with `childEnv()`-style environment (TS passes the
full hub environment) and with `--` before user-supplied names where the TS server passes
them unchecked (container actions/logs/inspect, `systemctl --user`, `pacman -Qi`).

Repository languages use GitHub Linguist data generated from the `linguist-languages`
npm package into `src/languages_data.rs`; regenerate it with
`node crates/server/build/languages.mjs` after updating the package.
