import { existsSync, readFileSync, rmSync, statSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { GitAuthProblem, GitLoginBinding, GitLoginChoice, GitLoginInfo, GitLoginInput, GitLoginKind, GitLoginsOf } from '@hubness/shared';
import { gitBindingRows, gitLoginRows, projects, type GitLoginRow, type GitOwner } from './db/index.ts';
import { tx } from './db/connection.ts';
import { HttpError } from './errors.ts';
import { decrypt, encrypt } from './secrets.ts';
import { config } from './config.ts';
import { execSync, shq, shqAlways } from './proc.ts';
import { startJob } from './terminal.ts';

/**
 * Git logins (token or login + password over https), several per host. One of a host's logins
 * is its default; a project or a group may pick another one for a host (its binding), and the
 * login a project uses for a host is: the project's own → one of its groups' → the host's
 * default → none. The hub's own git runs (fetch / pull / push from the Git panel, clone) get
 * it through our credential helper (git-credential-helper.ts) via the environment of that one
 * git process. An agent gets a project's login only when its binding says so (`agents`), and
 * then only for that host (agentGitAccess). The secret is encrypted like project secrets
 * (secrets.ts), the host being its context.
 */

// AAD namespace: a row copied to another host won't decrypt
const NS = 'git-credential';
const KINDS: GitLoginKind[] = ['token', 'password'];
const HOST_RE = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/;

/** "https://user@GitLab.example.com:8443/x" or "gitlab.example.com" → "gitlab.example.com". */
export function normalizeHost(input: string): string | null {
  let h = input.trim().toLowerCase();
  h = h.replace(/^[a-z]+:\/\//, '').replace(/^[^@/]*@/, '');
  h = h.split('/')[0]!.replace(/:\d+$/, '');
  return HOST_RE.test(h) && h.length <= 253 ? h : null;
}

const info = (r: GitLoginRow): GitLoginInfo => ({
  id: r.id,
  host: r.host,
  name: r.name,
  username: r.username,
  kind: r.kind as GitLoginKind,
  isDefault: r.isDefault,
  authorName: r.authorName,
  authorEmail: r.authorEmail,
  createdAt: r.createdAt,
  updatedAt: r.updatedAt,
  status: r.checkStatus === 'ok' || r.checkStatus === 'failed' ? r.checkStatus : 'unknown',
  checkedAt: r.checkedAt,
  account: r.account,
  error: r.checkError,
  avatar: r.hasAvatar,
});

export const listGitLogins = (): GitLoginInfo[] => gitLoginRows.list().map(info);

export function gitLoginOr404(id: string): GitLoginRow {
  const r = gitLoginRows.get(id);
  if (!r) throw new HttpError(404, 'Git login not found');
  return r;
}

export const gitLoginInfo = (id: string): GitLoginInfo => info(gitLoginOr404(id));

/** The decrypted secret of a stored login; null when the secret key no longer opens it. */
export function secretOf(row: { host: string; secret: string }): string | null {
  try {
    return decrypt(NS, row.host, row.secret);
  } catch {
    return null;
  }
}

// the credential protocol is line-based: no newlines or NUL inside values
const clean = (s: string) => !/[\r\n\0]/.test(s);

function text(v: unknown, field: string, max: number): string {
  const s = typeof v === 'string' ? v.trim() : '';
  if (s.length > max || !clean(s)) throw new HttpError(400, `${field}: one line of at most ${max} characters`);
  return s;
}

function email(v: unknown): string {
  const s = text(v, 'Author e-mail', 254);
  if (s && !/^[^\s@<>]+@[^\s@<>]+$/.test(s)) throw new HttpError(400, 'Author e-mail: an address like name@example.com');
  return s;
}

function kindOf(v: unknown): GitLoginKind {
  if (!KINDS.includes(v as GitLoginKind)) throw new HttpError(400, 'kind must be token or password');
  return v as GitLoginKind;
}

function usernameOf(v: unknown): string {
  const username = typeof v === 'string' ? v.trim() : '';
  if (!username || username.length > 256 || !clean(username)) throw new HttpError(400, 'Username is required');
  return username;
}

function secretIn(v: unknown, kind: GitLoginKind): string {
  const secret = typeof v === 'string' ? v : '';
  if (!secret || secret.length > 4096 || !clean(secret)) throw new HttpError(400, kind === 'token' ? 'Token is required' : 'Password is required');
  return secret;
}

/** `POST /git-logins`: a host's first login becomes its default. */
export function createGitLogin(b: GitLoginInput): GitLoginInfo {
  const host = normalizeHost(typeof b.host === 'string' ? b.host : '');
  if (!host) throw new HttpError(400, 'Host: a domain name like gitlab.example.com');
  const kind = kindOf(b.kind);
  const username = usernameOf(b.username);
  const secret = secretIn(b.secret, kind);
  const id = randomUUID();
  const fields = { name: text(b.name, 'Name', 100), authorName: text(b.authorName, 'Author name', 200), authorEmail: email(b.authorEmail) };
  tx(() => {
    gitLoginRows.insert({ id, host, username, kind, secret: encrypt(NS, host, secret), ...fields });
    if (b.isDefault === true) gitLoginRows.makeDefault(id, host);
    gitLoginRows.ensureDefault(host);
  });
  return gitLoginInfo(id);
}

/**
 * `PATCH /git-logins/:id`: what is given changes. The secret is kept when left out, a new
 * username or kind needs it again (it belongs to them). The host never changes: it is
 * the secret's context.
 */
export function updateGitLogin(id: string, b: GitLoginInput): GitLoginInfo {
  const row = gitLoginOr404(id);
  if (b.host !== undefined && normalizeHost(b.host) !== row.host) throw new HttpError(400, 'The host of a login can’t change: add a new login');
  const name = b.name === undefined ? row.name : text(b.name, 'Name', 100);
  const authorName = b.authorName === undefined ? row.authorName : text(b.authorName, 'Author name', 200);
  const authorEmail = b.authorEmail === undefined ? row.authorEmail : email(b.authorEmail);
  const kind = b.kind === undefined ? (row.kind as GitLoginKind) : kindOf(b.kind);
  const username = b.username === undefined ? row.username : usernameOf(b.username);
  const loginChanged = b.secret !== undefined || kind !== row.kind || username !== row.username;
  const secret = loginChanged ? secretIn(b.secret, kind) : null;
  if (b.isDefault === false && row.isDefault) throw new HttpError(400, 'A host keeps a default login: make another one the default');
  tx(() => {
    gitLoginRows.describe(id, name, authorName, authorEmail);
    // an author the person emptied is not filled again by the next check
    if (authorName || authorEmail) gitLoginRows.setAuthorCleared(id, false);
    else if (row.authorName || row.authorEmail) gitLoginRows.setAuthorCleared(id, true);
    if (secret !== null) gitLoginRows.setLogin(id, username, kind, encrypt(NS, row.host, secret));
    if (b.isDefault === true) gitLoginRows.makeDefault(id, row.host);
  });
  return gitLoginInfo(id);
}

/** `DELETE /git-logins/:id`: its bindings go with it; another login of the host becomes the default. */
export function deleteGitLogin(id: string): GitLoginInfo[] {
  const row = gitLoginRows.get(id);
  if (row)
    tx(() => {
      gitLoginRows.delete(id);
      gitLoginRows.ensureDefault(row.host);
    });
  return listGitLogins();
}

// ---------- which login a project / group uses ----------

interface Resolved {
  login: GitLoginRow | null;
  agents: boolean;
  source: GitLoginChoice['source'];
  groupId: string | null;
}

/** The login of an owner for a host: the project's own → one of its groups' → the host's default. */
export function resolveLogin(owner: GitOwner | null, host: string): Resolved {
  if (owner) {
    const own = gitBindingRows.of(owner).find((b) => b.host === host);
    const fromGroup = !own && 'project' in owner ? gitBindingRows.ofProjectGroups(owner.project).find((b) => b.host === host) : undefined;
    const b = own ?? fromGroup;
    const login = b ? gitLoginRows.get(b.loginId) : null;
    if (b && login) return { login, agents: b.agents, source: own ? ('project' in owner ? 'project' : 'group') : 'group', groupId: b.groupId };
  }
  const d = gitLoginRows.defaultOf(host);
  return d ? { login: d, agents: false, source: 'default', groupId: null } : { login: null, agents: false, source: 'none', groupId: null };
}

/** `GET /projects/:id/git-logins` and the group's: the bindings and, per host, what is used. */
export function gitLoginsOf(owner: GitOwner, remoteHosts: string[]): GitLoginsOf {
  const bindings: GitLoginBinding[] = gitBindingRows.of(owner).map((b) => ({ host: b.host, loginId: b.loginId, agents: b.agents }));
  const fromGroups = 'project' in owner ? gitBindingRows.ofProjectGroups(owner.project).map((b) => b.host) : [];
  const hosts = [...new Set([...remoteHosts, ...bindings.map((b) => b.host), ...fromGroups])].sort();
  const effective = hosts.map((host): GitLoginChoice => {
    const r = resolveLogin(owner, host);
    return { host, loginId: r.login?.id ?? null, agents: r.agents, source: r.source, groupId: r.groupId };
  });
  return { bindings, effective };
}

/** `PUT /projects/:id/git-logins` and the group's: replace the owner's bindings (one per host, the login's own host). */
export function setGitLoginBindings(owner: GitOwner, list: { loginId: string; agents?: boolean | null }[]): void {
  const seen = new Set<string>();
  const rows = list.map((b) => {
    const login = gitLoginRows.get(b.loginId);
    if (!login) throw new HttpError(400, `No git login ${b.loginId}`);
    if (seen.has(login.host)) throw new HttpError(400, `Two logins for ${login.host}: one per host`);
    seen.add(login.host);
    return { host: login.host, loginId: login.id, agents: b.agents === true };
  });
  tx(() => gitBindingRows.replace(owner, rows));
}

/** The project cloned with a chosen login keeps it (agents off). */
export function bindGitLogin(projectId: string, loginId: string) {
  const login = gitLoginRows.get(loginId);
  if (login) gitBindingRows.set({ project: projectId }, login.host, login.id, false);
}

/** The author to write into a repository whose `origin` is on this host. */
export function authorFor(owner: GitOwner | null, host: string): { name: string; email: string } | null {
  const l = resolveLogin(owner, host).login;
  // half an author (a name with somebody else's e-mail) is worse than none
  return l && l.authorName && l.authorEmail ? { name: l.authorName, email: l.authorEmail } : null;
}

/** `localhost` and 127.x.x.x: the only hosts a login goes to over plain http (nobody listens in between). */
export const isLoopback = (host: string) => host === 'localhost' || /^127(\.\d{1,3}){3}$/.test(host);

/** Where a login may go: an https address (http on this machine only), as `host` or `host:port`. */
export interface HttpsTarget {
  host: string;
  /** `host`, or `host:port` for a port that is not the scheme's own. */
  key: string;
  /** The repository's path on the host, without `.git` and the slashes around it. */
  path: string;
  https: boolean;
}

export function httpsTarget(url: string): HttpsTarget | null {
  const m = url.trim().match(/^(https?):\/\/(?:[^@/]+@)?([\w.-]+)(?::(\d+))?(?:\/(.*))?$/i);
  if (!m) return null;
  const scheme = m[1]!.toLowerCase();
  const host = m[2]!.toLowerCase();
  if (scheme === 'http' && !isLoopback(host)) return null;
  const port = m[3] && Number(m[3]) !== (scheme === 'https' ? 443 : 80) ? `:${Number(m[3])}` : '';
  const path = (m[4] ?? '').replace(/[?#].*$/, '').replace(/\/+$/, '').replace(/\.git$/, '');
  return { host, key: host + port, path, https: scheme === 'https' };
}

const httpsTargets = (urls: string[]) => urls.map(httpsTarget).filter((t): t is HttpsTarget => t !== null);

/** Decrypted logins for these addresses, by `host[:port]` (rows that can't be decrypted are skipped). */
function credentialsFor(targets: HttpsTarget[], pick: (host: string) => GitLoginRow | null): Record<string, { username: string; password: string }> {
  const out: Record<string, { username: string; password: string }> = {};
  for (const t of targets) {
    if (Object.hasOwn(out, t.key)) continue;
    const r = pick(t.host);
    const password = r ? secretOf(r) : null;
    // secret key rotated without the old one: behave as if nothing is stored
    if (r && password !== null) out[t.key] = { username: r.username, password };
  }
  return out;
}

const HELPER = fileURLToPath(new URL('./git-credential-helper.ts', import.meta.url));

/**
 * `-c` options and environment that make git use the stored logins for these remote
 * URLs: the owner's (see resolveLogin), else the hosts' defaults; `login` — this one login for
 * its host (a clone with a chosen login), null — none at all. The first empty
 * `credential.helper` clears helpers from every config level (including the repository's
 * own), so the login isn't also passed to them on `store`. A login goes only to the address a
 * remote names: over https (http on this machine only), to that port. Nothing is returned when
 * no login is stored for these hosts, and git keeps the user's own helpers.
 */
export function gitAuthFor(urls: string[], owner: GitOwner | null = null, login?: GitLoginRow | null): { args: string[]; env: Record<string, string> } {
  const creds = credentialsFor(httpsTargets(urls), (host) => (login === undefined ? resolveLogin(owner, host).login : login?.host === host ? login : null));
  if (!Object.keys(creds).length) return { args: [], env: {} };
  return {
    args: ['-c', 'credential.helper=', '-c', `credential.helper=!${shqAlways(process.execPath)} ${shqAlways(HELPER)}`],
    env: { HUB_GIT_CREDENTIALS: JSON.stringify(creds) },
  };
}

/**
 * The agent's credential helper for one host (the same text as `AGENT_HELPER` in git_auth.rs):
 * plain sh, so it works inside the sandbox too; the login is in the turn's environment.
 */
export const agentHelper = (i: number) => `!f() { test "$1" = get && printf 'username=%s\\npassword=%s\\n' "$HUB_GIT_USER_${i}" "$HUB_GIT_PASS_${i}"; }; f`;

/** The remote URLs in the text of a git config file (`[remote "x"] url = …`, `pushurl = …`). */
export function remoteUrlsInConfig(text: string): string[] {
  const out: string[] = [];
  let remote = false;
  for (const raw of text.split('\n')) {
    const line = raw.trim();
    const section = line.match(/^\[\s*([\w.-]+)/);
    if (section) remote = section[1]!.toLowerCase() === 'remote';
    const m = remote && !section ? line.match(/^(?:url|pushurl)\s*=\s*(.*)$/i) : null;
    const url = m?.[1]!.replace(/\s[#;].*$/, '').replace(/^"(.*)"$/, '$1').trim();
    if (url) out.push(url);
  }
  return out;
}

/**
 * The remote URLs of a project's repository, read from its config file without starting git (a
 * turn's start can't wait). A linked worktree's config is its main repository's.
 */
export function projectRemoteUrls(projectId: string): string[] {
  const dir = projects.get(projectId)?.path;
  if (!dir) return [];
  try {
    let gitDir = join(dir, '.git');
    if (statSync(gitDir).isFile()) {
      gitDir = resolve(dir, readFileSync(gitDir, 'utf8').replace(/^gitdir:\s*/, '').trim());
      if (existsSync(join(gitDir, 'commondir'))) gitDir = resolve(gitDir, readFileSync(join(gitDir, 'commondir'), 'utf8').trim());
    }
    return remoteUrlsInConfig(readFileSync(join(gitDir, 'config'), 'utf8'));
  } catch {
    return [];
  }
}

// a repository path that can stand in a config key as it is
const KEY_PATH = /^[\w.~%+-]+(\/[\w.~%+-]+)*$/;

/**
 * The logins an agent's turn may use: the owners' bindings marked `agents`. Git gets them
 * through `GIT_CONFIG_*`, scoped by URL: an empty helper first clears the user's own helpers
 * for that address, other hosts keep theirs.
 * - each host once (the first owner wins), also on the ports the projects' remotes name
 *   (git matches the port exactly);
 * - a repository whose project uses another login for that host — or none for agents — gets
 *   its own answer for its path, so a group session pushes each member with its own login.
 */
export function agentGitAccess(owners: GitOwner[], remoteUrls: (projectId: string) => string[] = projectRemoteUrls): { env: Record<string, string>; context: string } {
  const allowed = (o: GitOwner, host: string): GitLoginRow | null => {
    const r = resolveLogin(o, host);
    return r.login && r.agents && r.source !== 'default' ? r.login : null;
  };
  const picked = new Map<string, GitLoginRow>();
  for (const o of owners) {
    const hosts = [...gitBindingRows.of(o), ...('project' in o ? gitBindingRows.ofProjectGroups(o.project) : [])].map((b) => b.host);
    for (const host of hosts) {
      const login = picked.has(host) ? null : allowed(o, host);
      if (login) picked.set(host, login);
    }
  }
  // URL scopes (what follows `https://`) and whose login answers there: hosts first, then the
  // repositories — git lets a longer match replace a shorter one, in this order
  const wide = new Map<string, GitLoginRow | null>(picked);
  const repos = new Map<string, GitLoginRow | null>();
  for (const o of owners) {
    if (!('project' in o)) continue;
    for (const t of httpsTargets(remoteUrls(o.project))) {
      const host = picked.get(t.host);
      if (!t.https || !host) continue;
      if (!wide.has(t.key)) wide.set(t.key, host);
      const own = allowed(o, t.host);
      if (own?.id === host.id || !KEY_PATH.test(t.path)) continue;
      for (const scope of [`${t.key}/${t.path}`, `${t.key}/${t.path}.git`]) if (!repos.has(scope)) repos.set(scope, own);
    }
  }
  const env: Record<string, string> = {};
  const lines: string[] = [];
  const index = new Map<string, number | null>();
  let n = Number(process.env.GIT_CONFIG_COUNT) || 0;
  for (const [scope, login] of [...wide, ...repos]) {
    if (login && !index.has(login.id)) {
      const password = secretOf(login);
      index.set(login.id, password === null ? null : index.size);
      if (password !== null) {
        env[`HUB_GIT_USER_${index.get(login.id)}`] = login.username;
        env[`HUB_GIT_PASS_${index.get(login.id)}`] = password;
      }
    }
    const i = login ? index.get(login.id)! : null;
    // a login the secret key no longer opens: as if it were not there
    if (login && i === null) continue;
    for (const value of i === null ? [''] : ['', agentHelper(i)]) {
      env[`GIT_CONFIG_KEY_${n}`] = `credential.https://${scope}.helper`;
      env[`GIT_CONFIG_VALUE_${n}`] = value;
      n++;
    }
    // told once per host and per repository (not per port or spelling)
    if (scope.endsWith('.git') && repos.has(scope)) continue;
    if (wide.has(scope) && !picked.has(scope)) continue;
    const who = login ? (login.account || login.username).replace(/[`\r\n]/g, '') : '';
    lines.push(login ? `- ${scope} — as \`${who}\`${login.name ? ` (${login.name.replace(/\n/g, ' ')})` : ''}` : `- ${scope} — no login for agents (this repository's own choice)`);
  }
  if (!lines.length) return { env: {}, context: '' };
  env.GIT_CONFIG_COUNT = String(n);
  const context =
    '## Git logins\nGit in this session can fetch and push over HTTPS to these hosts with the login the hub holds for this project (no need to ask for a token; don\'t print or store it):\n' +
    lines.join('\n');
  return { env, context };
}

/** Recognise "access refused" in git's output of a network operation. */
export function authProblem(output: string, remoteHosts: string[]): GitAuthProblem | null {
  const hostOf = (s: string) => normalizeHost(s) ?? s;
  let m = output.match(/could not read (?:Username|Password) for '(https?):\/\/([^'/]+)/i);
  if (m) return { host: hostOf(m[2]!), protocol: 'https', reason: 'missing' };
  m = output.match(/Authentication failed for '(https?):\/\/([^'/]+)/i);
  if (m) return { host: hostOf(m[2]!), protocol: 'https', reason: 'rejected' };
  m = output.match(/unable to access '(https?):\/\/([^'/]+)[^']*': The requested URL returned error: (401|403)/i);
  if (m) return { host: hostOf(m[2]!), protocol: 'https', reason: 'rejected' };
  m = output.match(/(?:[\w.-]+@)?([\w.-]+): Permission denied \(publickey/i);
  if (m) return { host: hostOf(m[1]!), protocol: 'ssh', reason: 'missing' };
  if (/Host key verification failed/i.test(output)) {
    m = output.match(/host key is known for ([\w.-]+)/i);
    const host = m ? m[1]! : remoteHosts.length === 1 ? remoteHosts[0]! : '';
    return { host, protocol: 'ssh', reason: 'hostkey' };
  }
  return null;
}

// ---------- sign-in with the GitHub CLI ----------

/** The gh the hub downloads when the host has none (GitHub's release archives). */
const GH_VERSION = '2.83.1';
/** `<data>/gh`: the downloaded gh (`bin/gh`) and a throwaway config for one sign-in. */
const ghRoot = () => join(config.dataDir, 'gh');

/**
 * The sign-in as a shell script (the same text as `gh_login_script` in `git_auth.rs`):
 * `gh auth login --web` prints a one-time code and the device page, then waits for the
 * approval. The config is a throwaway folder and the token is kept in it (not the system
 * keyring); `ssh` + `--skip-ssh-key` keeps gh away from the git config.
 */
export function ghLoginScript(root: string, host: string): string {
  const bin = `${root}/bin/gh`;
  const dl = `${root}/dl`;
  const base = `https://github.com/cli/cli/releases/download/v${GH_VERSION}/gh_${GH_VERSION}_`;
  return [
    'set -e',
    'fetch() { if command -v curl >/dev/null 2>&1; then curl -fsSL "$1"; else wget -qO- "$1"; fi; }',
    'if command -v gh >/dev/null 2>&1; then GH=gh; else',
    `  GH=${shq(bin)}`,
    '  if [ ! -x "$GH" ]; then',
    '    case "$(uname -s)-$(uname -m)" in',
    '      Linux-x86_64) A=linux_amd64 ;; Linux-aarch64|Linux-arm64) A=linux_arm64 ;; Darwin-arm64) A=macOS_arm64 ;; Darwin-x86_64) A=macOS_amd64 ;;',
    "      *) echo 'No GitHub CLI for this platform: install gh'; exit 1 ;;",
    '    esac',
    `    echo "Downloading the GitHub CLI ${GH_VERSION}…"`,
    `    rm -rf ${shq(dl)} && mkdir -p ${shq(dl)} ${shq(`${root}/bin`)}`,
    '    case "$A" in',
    `      macOS*) fetch "${base}$A.zip" > ${shq(`${dl}/gh.zip`)} && (cd ${shq(dl)} && unzip -q gh.zip) ;;`,
    `      *) fetch "${base}$A.tar.gz" | tar -xz -C ${shq(dl)} ;;`,
    '    esac',
    `    cp ${shq(dl)}/gh_${GH_VERSION}_"$A"/bin/gh "$GH"`,
    `    rm -rf ${shq(dl)}`,
    '  fi',
    'fi',
    `export GH_CONFIG_DIR=${shq(`${root}/config`)}`,
    'rm -rf "$GH_CONFIG_DIR"',
    `BROWSER=true GH_BROWSER=true "$GH" auth login --hostname ${shq(host)} --git-protocol ssh --skip-ssh-key --web --scopes workflow --insecure-storage </dev/null`,
  ].join('\n');
}

/**
 * After a successful sign-in: the token and the account name from gh. It renews the login
 * asked for (`loginId`), else the host's login of that account, else becomes a new login.
 */
function ghCollect(host: string, loginId: string | null) {
  const cfg = join(ghRoot(), 'config');
  const own = join(ghRoot(), 'bin', 'gh');
  const gh = existsSync(own) ? own : 'gh';
  const run = (args: string[]) => {
    const r = execSync(gh, args, { env: { GH_CONFIG_DIR: cfg }, timeoutMs: 60_000 });
    const out = r.out.trim();
    return r.code === 0 && out ? out : null;
  };
  const token = run(['auth', 'token', '--hostname', host]);
  const login = run(['api', '--hostname', host, 'user', '--jq', '.login']);
  rmSync(cfg, { recursive: true, force: true });
  if (!token) throw new Error('gh signed in but gave no token');
  const username = login ?? 'git';
  const asked = loginId ? gitLoginRows.get(loginId) : null;
  const same = asked?.host === host ? asked : gitLoginRows.list().find((r) => r.host === host && (r.username === username || r.account === username));
  if (same) updateGitLogin(same.id, { username, kind: 'token', secret: token });
  else createGitLogin({ host, username, kind: 'token', secret: token });
}

/** Sign in to a GitHub host with the GitHub CLI (a terminal job); on success the token is saved (see ghCollect). */
export function ghLogin(b: { host?: unknown; loginId?: unknown; cols?: number; rows?: number }) {
  const host = normalizeHost(typeof b.host === 'string' ? b.host : '');
  if (!host) throw new HttpError(400, 'host: a domain like github.com');
  const loginId = typeof b.loginId === 'string' ? b.loginId : null;
  return startJob({
    title: `gh · ${host}`,
    command: ghLoginScript(ghRoot(), host),
    display: `gh auth login --hostname ${host} --web`,
    cols: b.cols,
    rows: b.rows,
    onExit: (code) => {
      if (code !== 0) return rmSync(join(ghRoot(), 'config'), { recursive: true, force: true });
      try {
        ghCollect(host, loginId);
      } catch (e) {
        console.error(`hubness: gh sign-in for ${host}: ${(e as Error).message}`);
      }
    },
  });
}
