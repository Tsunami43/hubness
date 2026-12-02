# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Fixed

- Git logins of a host added within the same millisecond are listed in the order they were
  added, not by their ids.

## [0.6.0] - 2026-12-02

### Changed

- A host no longer has a default git login. A login is used only where it was picked: by the
  project, else by its group; a project that picked none runs git without a login of the hub,
  even when the host has several. Cloning uses the login chosen in the dialog, and none when
  "No login" is left there. `isDefault` is gone from `/git-logins`, and `source` of a
  project's login is `project`, `group` or `none`.
- Projects that relied on a host's default login have no login after the update: pick one in
  the project's Git access tab (or in its group's).

## [0.5.1] - 2026-12-01

### Fixed

- An agent in a sandboxed project was killed ten seconds into its turn ("Claude Code exited
  with code null", an approval card left "Not answered"). The sandbox ends with the thread
  that started it, and since 0.5.0 that thread was let go after ten idle seconds; agents now
  start from a thread that lives as long as the hub. Chats without a project were not affected.

## [0.5.0] - 2026-12-01

### Added

- Subagents and commands are created on their Harness pages ("New subagent", "New
  command"): a name, a description and the instructions or prompt, global or for the picked
  project, written as each picked agent's own markdown file (OpenCode's with
  `mode: subagent`). A click on a badge opens the file in an editor, with a move to the hub
  trash; the folders each agent reads are listed under the table. The Plugins page shows how
  each agent installs plugins (the `claude plugin` commands, OpenCode's `opencode.json`).
- The TUI follows the hub's version: on a remote hub that runs another hubness version it
  offers to install that version (newer or older, signed) and reopens on the same hub; `n`
  keeps its own version until the hub changes. A machine with its own hub service is only
  told how (`hubness server restart` or `hubness update --version X`): the hub is never
  changed for a TUI.
- Several git logins per host (System → Git access): a personal and a work account on
  github.com side by side, each with a name and a commit author. One of a host's logins is
  its default; a project or a group picks another one per host in its new Git access tab
  (the project's own → its group's → the host's default). Cloning asks which login clones
  and later pushes a repository — the project keeps it — and offers to add one for a
  private repository. When a host refuses, the Git panel offers the host's logins to pick
  from, change or add.
- The commit author follows the login: the login a project pushes `origin` with writes its
  author (user.name, user.email) to the repository's own config — before a commit from the
  Git panel, an agent turn, a clone or a change of the project's login. It is filled from
  the account at the first check (GitHub's no-reply address when the e-mail is hidden).
- Agents may push with a project's login when its binding allows it ("Agents may push with
  it", off by default): the agent's own git gets that login for that host only, through a
  credential helper in its environment, and is told so in its context.
- The TUI catches up with the web app on git access: projects and groups get a Git access
  tab (pick the login per host, let agents push with it, add a host), Settings → Git access
  sets a login's name and commit author (`n`), and signing in again after a refusal renews
  the login the project uses with its username filled in.
- The TUI shows the hub's version in System → Overview, says when a newer release is out,
  and updates the hub with `U` where it can replace itself (`c` checks again).

- Agents can read and change the hub through the hub MCP (`hub_*` tools): `hub_context`
  tells what a project or group has — its SSH servers and what they are, git logins, the
  names of its secrets, run commands — and the agent can attach, create and test SSH
  connections, change a project or group and add run commands. Every change waits for a
  card in the chat, in any permission mode; "Allow for this session" lets that kind of
  change through until the hub restarts. No tool reveals a secret or a private key.
- MCP servers for projects (Harness → MCP → For projects): the hub keeps a server (Grafana,
  a database…) with its values encrypted, attaches it to projects and groups in their new
  MCP tab with a note on what it is for there, and hands it to their agent sessions for each
  turn — stdio or remote (http / sse) — without writing it into the agents' configs. The
  agent is told what each server reaches. The catalog can install a server for projects
  too. Agents add them as well (`hub_mcp_catalog`, `hub_mcp_add`, `hub_mcp_bind`,
  `hub_mcp_set`…): the values a server needs are typed by the person on the approval card
  (or passed from the chat), and never reach the feed.
- The rest of the hub for agents, on the same approval cards: the agents and the hub's
  settings (`hub_agents`, `hub_settings_update`), skills across the agents (`hub_skills`,
  `hub_skill_create`, `hub_skill_import` from a repository, `hub_skill_connect`), an agent's
  own rules files (`hub_rules`, `hub_rules_write`), and projects and groups
  (`hub_project_create`, `hub_project_clone`, `hub_group_create`, `hub_group_members`).

- The web git history draws the branch graph: lanes for parallel branches, merges and forks
  next to each commit.
- The TUI shows file icons and highlights code in the theme's colours.
- Signed releases: the release workflow signs `SHA256SUMS` with minisign, and `hubness update`
  installs an archive only when that signature checks out against the key built into the
  binary (`minisign.pub`). Releases made before signing are installed with
  `install.sh --version`.
- `HUBNESS_ALLOWED_HOSTS`: extra host names the hub answers to (a reverse proxy's domain).

### Changed

- The git logins API: `/api/git-credentials/:host` became `/api/git-logins` and
  `/api/git-logins/:id` (and `/check`, `/avatar`, `POST /api/git-logins/gh-login`), plus
  `/api/projects/:id/git-logins` and `/api/groups/:id/git-logins`; `POST /projects/clone`
  takes `loginId`. Stored logins move over as the defaults of their hosts.

- The Rust hub always requires its account, also for requests from this machine: a sandboxed
  agent shares the host network. Until the account exists the hub answers nothing but health
  and `/api/auth/*`; the web app no longer offers to skip the account form.
- The TypeScript server refuses a `HUBNESS_HOST` that is not loopback: it has no sign-in and
  is a development server.
- Both servers refuse to open a database written by a newer hubness.

- Hub tools: an approval card shows what will be written — the whole text, or the diff of a
  rules file — folded on the card (web) and in the full feed (TUI, `d`); a shortened line says
  how much of it is shown. "For this session" remembers a change to the same target only,
  never a card with values, and never a change to the hub's settings, an agent's rules file or
  a new or imported skill. Input is checked before the person is asked.
- Git: the hub's fetch, pull and push are refused, naming the key, when the repository's own
  git config sets a proxy, a URL rewrite, a program as credential helper, an upload / receive
  pack program, `remote.*.vcs`, `core.gitProxy` or `protocol.*`; staging, commits, checkouts
  and merges are refused when it names a filter, merge driver or signing program that your
  global config doesn't also hold (git-lfs set up with `git lfs install --local` only: move
  `filter.lfs.*` to the global config). Reads show the stored content with filters off.
  Needs git 2.26 or newer.
- Git logins: a stored login is sent only over https and to the port the remote names (plain
  http only to this machine).
- Sign-in back-off: wrong passwords are counted before they are checked and slowed down one
  at a time; the right password is never locked out by someone else's failures.
- Runs: the compose stop is derived only from a plain `[cd x &&] docker compose [options] up`,
  runs in that folder, and never for a run that ran in the sandbox; Start and removing the
  project wait for it (up to 60 s).
- `install.sh`: with minisign installed, a release from 0.5.0 on without `SHA256SUMS.minisig`
  is refused; without minisign it says plainly that the signature is not checked.
- Project subagents and commands that are symlinks leading out of the project are not listed.

### Removed

- The client build and `install.sh --tui-only`: hubness is one build on every machine, and a
  machine that only uses hubs elsewhere just doesn't start one (`--tui-only` now means
  `--no-start`). A client build's `hubness update` moves it onto the one build.
- Changing the password from the web app and the TUI (Settings → Account) and
  `PUT /api/auth/password`: the password is changed only on the hub machine with
  `hubness user passwd`, which signs the account out everywhere — a stolen session can no
  longer lock the owner out. Settings → Account keeps who is signed in and Log out.

### Fixed

- Sessions: deleting a session whose agent is running no longer crashes the server, and a
  deleted session's turn writes nothing; a turn ends cleanly when an ACP agent exits with
  calls unanswered, says "Stopped" when it exits after Stop, and its process group is killed
  at once when the hub shuts down; an approval is answered only for the run that asked;
  unanswered approvals of sessions cut off by a restart expire.
- A lagging event stream ends (and the client reconnects) instead of skipping lost events.
- Runs: stopping a `docker compose … up` run also stops its containers.
- Preview: an app's absolute redirects stay on the preview; a container app may use a port of
  the preview range; preview and hub ports are refused as a local app's port.
- Files: a folder deleted and made again is watched again (both servers); files that are not
  regular files (FIFOs, devices) are neither read nor searched.
- Git: chat attachments stay out of git when the project path is a symlink.
- Agents: one `GROK_HOME` / `CODEX_HOME` lookup per agent, so MCP edits, sign-in detection and
  the sandbox agree on the folder.
- SSH: each agent turn gets its own ssh folder, with a socket path under the macOS limit.
- Update: a stalled download fails after 30 s without a byte instead of hanging; voice input
  builds a released whisper.cpp instead of `master`.
- Web: late answers after a fast switch (pane, run commands, MCP catalog pages) are dropped;
  the git sync button no longer overlaps the branch picker.
- TUI: the Harness tabs get the answers to their own requests; message dialogs are sized by
  their wrapped lines; the selected git login stays selected when the list reorders.
- A Rust hub no longer freezes or answers 500 to everything after a session, project or group
  is deleted while its agent streams or its turn is starting (a lock held across the stop, a
  panic with the database locked).
- ACP agents: a turn ends when the agent exits during `session/set_mode` or
  `set_config_option`; an agent that ignores SIGTERM is killed after 3 s; an answer that
  arrives together with the exit is the result, not a crash.
- Runs: Stop of a compose run no longer takes the TypeScript server down when the project
  folder is gone.
- Files: a project folder deleted and made again, or swapped by renames, is watched again.
- A deleted session's raw agent log is removed with it.
- Hub tools: a change still waiting when its turn ends (answered, stopped, crashed) expires,
  also at startup for every session; a session deleted in any way takes its waiting changes
  with it; `hub_settings_update` is applied whole or not at all; `hub_mcp_add` by hand asks
  the values of an http / sse server as headers and `hub_mcp_set` sets headers; a session
  keeps at most two skill imports waiting.
- Git logins: an agent's login works on a non-standard port; in a group session each member
  repository answers with its own login; the commit author is written only whole and only
  into the project's own repository, the hub takes back the author it wrote when no login
  with one applies, and an author you emptied is not refilled by a check.
- MCP and extensions: subagent, command and skill frontmatter is quoted whenever YAML would
  not read the value back as the same string (`123`, `null`, `- text`); creating a subagent or
  command names every file in the way; a turn names the MCP servers it can't open when the
  secret key is unusable; `null` fields, a NUL and more than 100 bindings are refused by both
  servers; servers and variables named `__proto__` / `constructor` work.
- A fresh hub opened through Tailscale Serve or a proxy shows the account form and says where
  the account is created, instead of "The hub is not reachable".
- Agents' browser: previews of two sessions no longer take each other's pass.
- `install.sh` offers to create the account again; `hubness update` compares the whole version
  (0.4.1 is not 0.4.10); a non-UTF-8 environment variable no longer panics the hub.
- Web: panels and settings forms pick up hub changes an agent made (MCP, SSH and Git access
  bindings, project and group settings) — a save no longer wipes them, unsaved typing is kept
  and a conflict offers a reload; settings save only the fields that changed; a late save
  answer no longer lands on another project; rules, subagent and command editors never show
  the text from before the last save; the MCP catalog opens for the hub's servers when the
  agents' list failed to load; the history graph draws every commit beyond six parallel
  lanes; hosts of `git@host:1234/repo` and IPv6 addresses are recognised; changing the
  transport of a hub-kept MCP server removes the stored values of the other kind.
- TUI: a hub on a release from before signing is not offered for install (the installer
  command is named instead), and a failed switch to the hub's version is remembered and shown
  instead of exiting and asking again; the version question is confirmed only with `y`; the
  hub's version is read again after a reconnect; reconnects back off (1 s … 15 s) instead of
  spinning, and a session deleted elsewhere says so; a hub on this machine reached by its LAN
  or Tailscale name is recognised as local.
- TUI: the Harness sections work on a 0.4.9 hub, and values a newer hub may add no longer fail
  a screen; errors name the cause and quote 200 characters, not the whole body; the tab bar
  scrolls to the active tab and `Space t` reaches every tab; dialogs fit narrow terminals and
  wide characters; Esc cancels the "new MCP server" steps; `:wq` closes the editor only after
  the save succeeded; late answers are dropped instead of shown under the wrong title; hints
  name the keys that work.
- Client: live streams end after 90 s of silence and are reopened; a closed stream releases
  its connection; uploads have a time limit.
- CI: the release workflow refreshes apt lists before installing minisign; CI builds and tests
  the `embed-web` feature.

### Security

- Requests addressed to foreign host names are refused (DNS rebinding): both servers answer
  only to `localhost`, IP addresses, `HUBNESS_HOST`, `HUBNESS_ALLOWED_HOSTS` and the Tailscale
  Serve name, on `/api` and on preview ports.
- Each agent session's hub MCP server gets its own token that opens only that session's MCP
  routes; the hub-wide service token is gone.
- Claude Code gets its MCP config as a private file (0600 in a 0700 folder, removed with the
  process) instead of JSON on the command line.
- Every child process starts with the stripped environment: no `HUBNESS_*` setting or secret
  key reaches git hooks, agent CLIs or system tools.
- The sandbox mounts the agents' own config (settings, hooks, MCP servers, skills, rules)
  read-only: a sandboxed agent can no longer plant code that runs outside the sandbox.
- Git never runs programs named by the repository's config (hooks, fsmonitor, pagers, external
  diff, credential helpers); untracked diffs stay inside the project and option-like checkout
  names are rejected.
- Untrusted text on its way to an agent (system logs, page text, console lines) is fenced and
  labelled as data.

- Git: a stored login can no longer be drawn to another address through the repository's own
  config (a proxy, an `http://` remote, another port), and filters, textconv, merge drivers,
  signing programs and upload-pack programs named there never run from the hub.
- Hub tools: `hub_mcp_servers`, the attach card and addresses shown to agents no longer include
  a server's arguments, URL query or `user:password`.
- Sandbox: a project folder that contains hidden or read-only paths (a project in the home
  folder) no longer brings back `~/.ssh`, the hub's data or a writable agent config; the hub's
  service settings (`~/.config/hubness`) are hidden.
- A previewed app can no longer sign the user out by planting a `hubness_session` cookie.
- Versions reported by a hub or a release folder are accepted only as plain semver; update
  downloads are bounded in size; `.hub/hub.yaml` is read only as a regular file of at most
  256 KB; a Host header with unclosed brackets or non-ASCII bytes is not a known name.
- An agent config rewritten by the Rust hub is never world-readable while being written; the
  private MCP config of a Claude turn is removed also when the process can't be started.

## [0.4.9] - 2026-11-28

### Changed

- Deleting a session or emptying the archive has one button that removes everything: attached
  files and the folders of regular chats with what their agents made there. The separate
  "delete with folder" choice is gone; project and group folders are still never touched.
- System → Overview checks for a newer release every time the page opens (the cached answer
  shows meanwhile), so a new version shows up without pressing "Check".

## [0.4.8] - 2026-11-28

### Fixed

- CI: the SSH contract test waits for the agent process to exit before it checks that the
  turn's SSH folder is gone. Since 0.4.6 a session is idle at the agent's answer, a moment
  before the process exits; on slower CI machines the test checked too early (and its leftover
  connection then failed the next test). No change in the hub itself.

## [0.4.7] - 2026-11-28

### Changed

- Git logins moved from Settings to System → Git access, next to SSH; the old address
  `/settings/git` leads there.

### Fixed

- A turn whose answer is an error (for example `API Error: 529 overloaded`) no longer shows the
  session as failed for a moment before it settles as idle (a regression in 0.4.6).
- On a phone, confirmation dialogs opened from the sessions panel (Delete all in the archive,
  deleting a session) appeared under the panel and could not be seen until it was closed. With
  several actions, the dialog's buttons now stack full width on a narrow screen.

## [0.4.6] - 2026-11-28

### Fixed

- A chat no longer shows "agent is working" and the Stop button after the answer has arrived
  when the agent left a background task running (Claude Code waits for its background tasks
  before it exits). The turn ends at the agent's answer; if the agent comes back on its own
  when the task finishes, the chat shows it working again. A new message replaces the waiting
  process.
- Languages in Settings → Language are listed alphabetically by their own names; the voice
  input languages alphabetically in the interface language.

## [0.4.5] - 2026-11-28

### Changed

- Files attached in chats are kept per session (`.hub/attachments/<session id>/`); a session
  can no longer open another session's attachment. Files attached before this release stay
  where they are and still open.

### Fixed

- Deleting a session, or emptying the archive, now removes its attached files, including ones
  uploaded but never sent. Archiving still keeps them.
- Deleting a regular chat can also remove its folder (what the agent made there): the delete
  dialog offers "Delete with folder"; a plain delete keeps the folder.

## [0.4.4] - 2026-11-28

### Added

- System → Overview shows the hub's version above the host card, with an Update button when a
  newer release is out: the hub installs it (`hubness update`), restarts its service and the
  page reloads with the new version. `GET /api/system/version`, `POST /api/system/update`.

## [0.4.3] - 2026-11-28

### Fixed

- The mobile file list and list of changes show file-type icons, as on the desktop, instead
  of the same plain icon for every file.

## [0.4.2] - 2026-11-28

### Added

- Previews work on a hub opened through Tailscale Serve: the hub adds a Serve route for a
  preview port when the preview starts and removes it when it stops. It needs the right to
  change Serve (`sudo tailscale set --operator=$USER`, once); `HUBNESS_TAILSCALE=0` turns it
  off.

### Changed

- The Preview tab explains itself: with nothing to show it says how a preview starts, offers
  the command to run (the main one when no command has a port yet) and stays on the tab until
  the page appears; a command that runs without a known port, or that failed, is named with a
  way to its output. The output of a running command has an "Open preview" button.

### Fixed

- A preview whose port the browser can't reach (the hub opened through Tailscale Serve or a
  reverse proxy that passes only the hub's port) said nothing and showed a blank frame: it now
  says why and what to forward (on a Tailscale address: the command that lets the hub do it).
- A page the agent shows next to the chat (`open_pane` with `http://localhost:<port>`) was
  loaded from the user's own machine and failed on a hub opened from another device: it now
  goes through the project's preview, like the Preview tab.
- Phone view: "Open preview" on the Run tab did nothing — tools under More can now open each
  other, and the open tool survives a reload.

## [0.4.1] - 2026-11-28

### Added

- Git logins show whether they still work: Settings → Git access asks the host who the login
  is (GitHub, GitLab, Gitea / Forgejo, Bitbucket), shows the account's picture and name, and
  says when the host refuses the token. A login is checked when it is saved and again with
  the check button (TUI: `v`). The picture is kept by the hub, so a private host's works too.
  A password can't be checked this way — the hosts' APIs take tokens only.

### Changed

- Voice input is local only: the cloud transcription service (Groq, Mistral or another
  OpenAI-compatible server) is gone, speech never leaves the host. Settings that had it
  chosen count as off — pick Local in Settings → Voice input; its URL, model and stored key
  are dropped with the next save.
- SSH connections no longer have an environment label (prod / staging / dev): the
  description says what the server is, and whether it is prod or dev for a project goes into
  the note of its binding to that project or group. The API ignores `environment` from older
  clients and no longer returns it; the column stays in the database, unused.

### Fixed

- Phone, sessions list: "Move to archive" no longer shows around or through the rows (rounded
  and see-through rows in the glass and expressive styles let it peek out) and it is a real
  button now — a short swipe to the left leaves it open to tap, a long swipe archives at once,
  a tap on the open row closes it. A swipe on a row no longer drags the drawer too.
- Glass style: dialogs, sheets, menus, popovers, tooltips and toasts are opaque — the page's
  text no longer shows through them. A dialog opened inside a glass panel (Harness → MCP →
  Catalog / Add manually) covers the whole screen again instead of being trapped in that
  panel under its neighbours.

## [0.4.0] - 2026-11-28

### Added

- SSH connections (System → SSH): the hub keeps a key per server — generated or imported,
  encrypted like secrets, never shown again — and attaches connections to projects and
  groups with a note. Agent sessions there use them by name (`ssh <name>`, `scp`, git over
  SSH) through a per-turn ssh-agent, so the agent never sees a key, and read each
  connection's environment and description to tell prod from dev. A connection reaches
  agents only after "Test" has connected once and pinned the server's host key.
- A browser in the Preview tab: the address bar follows navigation inside the app, with
  back, forward and reload; phone, tablet and laptop sizes with rotation; full screen; a QR
  code for a real phone; a console of the page's errors and failed requests; "pick an
  element" that drafts a message for the agent.
- A browser for agents: `preview_open`, `preview_screenshot`, `preview_click`,
  `preview_type`, `preview_press`, `preview_eval` and `preview_console` drive a headless
  Chromium on the hub, so an agent looks at the app it builds — also at a phone size —
  instead of asking. Needs Chromium or Chrome on the hub machine (`HUBNESS_CHROME`); where
  its sandbox can't start (Ubuntu 23.10+, containers) set `HUBNESS_CHROME_ARGS=--no-sandbox`
  — the error says so when that is the reason.
- Four visual styles, each with its own palettes: Expressive (the default), Glass, Paper
  and Strict.
- A git client in the web app: changes, staging, commits, branches and history as a
  source-control view.
- A chat-first project view on phones, a five-item bottom bar and quick replies.
- Ten more interface languages (13 in all), with search on the language page.
- TUI: a `?` help panel and one key table, fuzzy pickers and live filters, Alt+Tab and
  Alt+Shift+Tab between tabs, the web app's logo as the header, sign-in to GitHub with a
  one-time code, an SSH section and an Account tab.

### Changed

- **One account.** hubness is single-user: the account set at the first sign-in is the only
  one. Roles, member permissions and Settings → Users are gone; Settings → Account changes
  the password and signs out (now also on phones). Agents share the machine's configs, git
  logins and files, so per-user rights could not be enforced. On upgrade the first account
  stays and any other account is deleted with its sessions.
- `hubness user` is `add` (while the hub has no account), `passwd` and `show`; `rm`, `role`
  and `list` are gone. The API has `PUT /api/auth/password` instead of `/api/users`.
- The preview proxy adds a small helper script to previewed pages (console, address bar,
  element picker); `HUBNESS_PREVIEW_INJECT=0` turns it off.
- Touch screens have roomier controls; boxes, tabs and bars are rounded in the smooth styles.
- The README is short; the details moved to `docs/guide.md`.

### Fixed

- The installed web app has PNG icons.
- TUI: `gg`, `G`, Ctrl+d and Ctrl+u work in every list.

## [0.3.8] - 2026-11-27

### Changed

- Voice input settings are simpler: Off / Local / Cloud service with one-line
  descriptions, and Groq and Mistral (Voxtral) as the cloud presets. The request to a
  service no longer sends `response_format`.
- On a phone the sessions panel takes the whole screen, and project groups are a
  full-width list whose project names end with an ellipsis instead of running off the
  screen.

### Fixed

- The focused field stays in view when the phone keyboard opens, also low in a sheet.
- The send button in the chat input is clearly visible on every theme.

## [0.3.7] - 2026-11-27

### Added

- Sign in to GitHub with a one-time code: for a GitHub host the git login form offers
  "Sign in with GitHub" — the hub shows a code and a link to github.com/login/device,
  waits for the approval and saves the token as the login, also with two-factor auth. It
  runs the GitHub CLI (downloaded by the hub when the host has none) in a throwaway config,
  away from the system keyring and the git config.

## [0.3.6] - 2026-11-27

### Fixed

- The voice setup overlay no longer hangs at 100% when the download ends while its live
  stream reconnects: a reconnect that finds the job already finished moves on to choosing
  the model and building whisper.cpp.

## [0.3.5] - 2026-11-27

### Changed

- Voice input setup is one click: choosing any model downloads it (with a percentage),
  chooses it and builds whisper.cpp if the hub has none, all in one overlay that waits for
  the steps; a failed step shows its log.

## [0.3.4] - 2026-11-27

### Added

- The git login form suggests hosts under the host field: the hosts of the projects'
  remotes that have no login yet, then github.com, gitlab.com, codeberg.org and
  bitbucket.org; a click fills the host in and shows its token link.

## [0.3.3] - 2026-11-27

### Added

- Adding a git login links to the token page of the host — GitHub, GitLab (also
  self-hosted), Gitea, Forgejo, Codeberg or Bitbucket — with the repository scopes already
  filled in where the hosting allows it, so a login works with two-factor auth without
  hunting through settings. An unknown domain gets the GitLab and Gitea links; a pasted URL
  or `git@host:repo` remote is reduced to its host.

## [0.3.2] - 2026-11-27

### Changed

- Voice input builds whisper.cpp by itself: choosing a downloaded model starts the build
  when the hub has none, and the page waits behind a progress overlay. The build no longer
  needs cmake or git on the host — it downloads the source archive and, if cmake is missing,
  a portable cmake into the data folder; only a C++ compiler and make are required. Models
  can be chosen only once downloaded.

## [0.3.1] - 2026-11-27

### Added

- User roles: an account is an admin (everything, including accounts) or a member. An admin
  gives a member projects (or all of them), sections (git, files, terminal and Run, board,
  System, Harness, hub settings), agents and models in Settings → Users → Access; the server
  enforces them and filters project, group and session lists. Chats outside projects belong
  to whoever started them. Existing accounts stay admins; the last admin can't be deleted or
  demoted, and `hubness user role <name> admin|member` changes a role from the shell.
- Eleven more interface languages: Ukrainian, German, French, Spanish, Italian, Portuguese,
  Polish, Turkish, Chinese, Japanese and Korean, each loaded only when chosen, and a search
  on the language page.

## [0.3.0] - 2026-11-27

### Added

- Voice input: a microphone in the chat input records speech and puts the transcript into
  the input to check before sending. Settings → Voice input picks where it is transcribed —
  whisper.cpp on the host (found on PATH or built from source by the hub, models from Tiny
  to Large v3 Turbo downloaded from the page, ffmpeg needed) or any OpenAI-compatible
  service such as Groq, OpenAI or speaches (the API key is stored encrypted). Browsers give
  the microphone only on localhost or over HTTPS; over plain HTTP the button offers an audio
  file instead.

## [0.2.4] - 2026-11-27

### Changed

- Mobile web app is easier to use with a finger: buttons, tabs, headers and list rows get
  a 44px hit area on touch screens (the desktop keeps its dense layout), the sessions drawer
  closes with a swipe to the right or a tap beside it, a session is archived by swiping its
  row to the left, and a session inside a project opens full screen like a chat.

## [0.2.3] - 2026-11-26

### Fixed

- Mobile web app feels native: the on-screen keyboard shrinks the screen instead of
  scrolling the page, the bottom navigation hides above it, fields no longer zoom the page
  in on focus (pinch and double-tap zoom are off too), the page doesn't bounce, the chat
  keeps its last message in view, and the sessions drawer and full-screen sheets slide in.

### Changed

- Releases ship two builds: Linux x86_64 and Apple silicon Macs; other machines use
  `install.sh --from-source`. CI checks Ubuntu and macOS.

## [0.2.2] - 2026-11-26

### Fixed

- The hub builds on macOS (`openpty` takes mutable pointers there); CI now builds and tests
  on macOS on every push, so 0.2.2 is the first release with binaries.

## [0.2.1] - 2026-11-26

### Fixed

- Release builds: both macOS targets build on Apple silicon runners (the Intel and
  macOS 14 images are gone), so 0.2.1 is the first release with binaries.
- `install.sh` passes shellcheck (a literal `~` shown to the user and matched on input).
- CI actions moved to their Node 24 majors.

## [0.2.0] - 2026-11-26

### Added

- Rust server implementing the whole API on the same SQLite data folder, with contract
  tests shared with the TypeScript server, and a terminal UI client on top of it.
- One `hubness` command: `serve`, `server start|stop|restart|status|logs|config|uninstall`
  (systemd user service), `user add|passwd|rm|list`, `tui`, `webapp` and `update`
  (self-update from GitHub Releases, `--check` for scripts). It comes in a full build (the
  hub with the web app inside) and a client build (TUI, webapp, update; no server code).
- User accounts with sign-in in the web app, the TUI and the API; a public address is
  refused while the hub has no accounts.
- `curl | sh` installer (`--tui-only` for the client build, `--from-source`, `--data-dir`)
  and release builds for Linux and macOS on x86_64 and aarch64.
- Harness Extensions: MCP servers in the agents' own configs with a catalog from the MCP
  Registry, skills across agents, rules, subagents, commands and plugins.

### Changed

- The pre-release Rust binaries `hubcli` and `hubtui` are replaced by `hubness` (`hubtui`
  is now `hubness tui`). The installer removes the old binaries and moves a service that
  runs `hubcli` over to `hubness`; `hubness server start` also rewrites such a unit.
- Faster feeds, file trees and the preview proxy (less re-rendering, no blocking I/O).

## [0.1.0] - 2026-11-24

### Added

- pnpm monorepo: `apps/server`, `apps/web`, `packages/shared`.
- Hono API server with SSE streams, SQLite storage and migrations, CSRF guard.
- Agent adapters for Claude Code, Codex (ACP), OpenCode and Grok behind one
  `AgentModule` interface; permission approvals; hub MCP server with `open_pane`.
- Projects, project groups, inbox chats, project manifest `.hub/hub.yaml`.
- Git client: status, staging, commits, branches, history, provider logins.
- Local and bubblewrap sandbox environments, encrypted project secrets.
- Run commands, interactive shells and a per-port preview proxy.
- System page: Docker containers, systemd units, packages, "ask about this".
- Harness page to install, update and sign in to agent CLIs.
- React web UI: chats, workspace with explorer, editor and terminal, settings,
  English and Russian localization.
- Server test suite with agent output fixtures.
- README, CLAUDE.md, CONTRIBUTING.md and MIT license.
