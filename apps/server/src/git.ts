import { execFile, execFileSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import type { GitBranch, GitCommit, GitFile, GitLogResponse, GitOpResult, GitRepoState, GitStash, GitStatus } from '@hubness/shared';
import { childEnv } from './config.ts';
import { authorFor, authProblem, gitAuthFor } from './git-auth.ts';
import { parseRemote } from './git-providers.ts';
import { shq } from './proc.ts';

interface ExecResult {
  code: number;
  stdout: string;
  stderr: string;
}

/**
 * Put before every hub git call: a sandboxed agent can write `.git/config` and hooks, and the
 * hub runs git outside the sandbox, so programs the repository names are never started. Only
 * https, http, ssh and local-path transports are used (no remote helper such as `ext::`).
 * Enough for calls that only list or read config (`ls-files`, `check-ignore`, `config`);
 * everything else goes through `git()` below, which also handles what can't be switched off
 * with a fixed option (see repoGuard).
 */
export const SAFE_GIT_ARGS = [
  ...['core.fsmonitor=false', 'core.hooksPath=/dev/null', 'core.askPass=', 'submodule.recurse=false'],
  ...['protocol.allow=never', 'protocol.https.allow=always', 'protocol.http.allow=always', 'protocol.ssh.allow=always', 'protocol.file.allow=always'],
].flatMap((c) => ['-c', c]);

/**
 * Keys of a repository's own config (`.git/config`, a worktree's, files they include) that start
 * a program or send the connection elsewhere. The same expression as `NAMED` in git.rs.
 */
const NAMED =
  '^(filter\\..*\\.(clean|smudge|process)|merge\\..*\\.driver|gpg\\.(.*\\.)?program|gpg\\.ssh\\.defaultkeycommand|http\\..*|url\\..*|credential\\..*|remote\\..*\\.(proxy|proxyauthmethod|vcs|uploadpack|receivepack)|core\\.gitproxy|protocol\\..*)$';
const FILTER_KEY = /^filter\.(.*)\.(clean|smudge|process)$/;
const CONTENT_KEY = /^(filter\.|merge\.|gpg\.)/;

/**
 * A `credential.*` key that starts no program of the repository's choosing: anything but a
 * helper, and a helper that is one of git's own by name (`credential.helper = store` is what
 * people set by hand). The same rule as `harmless_credential_key` in git.rs.
 */
export const harmlessCredentialKey = (key: string, value: string) =>
  key.startsWith('credential.') && (!key.endsWith('.helper') || /^(store|cache|osxkeychain|manager|manager-core|libsecret|wincred)?$/.test(value));

/** What the repository's own config would make git do, and how the hub's git avoids it. */
export interface RepoGuard {
  /** `-c` options that switch the repository's filters off (reads show the stored content). */
  args: string[];
  /** The key that keeps the hub from changing files and commits here (a filter, merge driver or signing program). */
  write: string | null;
  /** The key that keeps the hub from fetching, pulling and pushing here (a proxy, URL rewrite, credential helper…). */
  net: string | null;
  /** Nothing can run: the config can't be read, or a key can't be overridden. */
  fatal: string | null;
}

/** The message of an operation the hub refuses (the same text as `blocked_message` in git.rs). */
export const blockedMessage = (key: string) =>
  `This repository's own git config sets ${key}, which starts a program or sends the connection elsewhere, so hubness doesn't run this here. Remove it (git config --unset-all '${key}') or set it in your global git config instead.`;

/**
 * Read what the repository's own config names. A value that the user's global or system config
 * also holds is the user's own (git-lfs set up both ways) and is left alone. The rest:
 * filters are switched off for this run, and operations that would need them — or that would
 * carry a login past a proxy or a rewritten URL — are refused with the key in the message.
 */
export async function repoGuard(cwd: string): Promise<RepoGuard> {
  const r = await run(cwd, [...SAFE_GIT_ARGS, 'config', '--show-scope', '--includes', '-z', '--get-regexp', NAMED]);
  const guard: RepoGuard = { args: [], write: null, net: null, fatal: null };
  if (r.code === 1 && !r.stdout) return guard;
  if (r.code !== 0) return { ...guard, fatal: r.stderr.trim() || 'git config failed' };
  const parts = r.stdout.split('\0');
  const own: [string, string][] = [];
  const outside = new Map<string, string[]>();
  for (let i = 0; i + 1 < parts.length; i += 2) {
    const scope = parts[i]!;
    const nl = parts[i + 1]!.indexOf('\n');
    const key = nl < 0 ? parts[i + 1]! : parts[i + 1]!.slice(0, nl);
    const value = nl < 0 ? '' : parts[i + 1]!.slice(nl + 1);
    if (scope === 'local' || scope === 'worktree') own.push([key, value]);
    else outside.set(key, [...(outside.get(key) ?? []), value]);
  }
  const filters = new Set<string>();
  for (const [key, value] of own) {
    if (outside.get(key)?.includes(value)) continue;
    if (harmlessCredentialKey(key, value)) continue;
    const filter = key.match(FILTER_KEY);
    if (filter) {
      // `-c name=value` ends the name at the first "=": such a driver can't be switched off
      if (/[=\n]/.test(filter[1]!)) return { ...guard, fatal: blockedMessage(key) };
      guard.args.push('-c', `${key}=${outside.get(key)?.at(-1) ?? ''}`);
      filters.add(filter[1]!);
    }
    if (CONTENT_KEY.test(key)) guard.write ??= key;
    else guard.net ??= key;
  }
  // a required filter that is switched off would fail the run
  for (const name of filters) guard.args.push('-c', `filter.${name}.required=false`);
  return guard;
}

/** The git subcommand of an argument list (after the leading `-c name=value` pairs). */
function subcommand(args: string[]): { at: number; name: string; sub: string } {
  let at = 0;
  while (args[at] === '-c') at += 2;
  return { at, name: args[at] ?? '', sub: args[at + 1] ?? '' };
}

const PLAIN = new Set(['config', 'rev-parse', 'for-each-ref', 'symbolic-ref', 'remote', 'branch', 'log']);
const READ = new Set(['status', 'diff', 'show']);
const NET = new Set(['fetch', 'pull', 'push']);

/**
 * How much of the repository's config a git call meets: `plain` — none of its programs (refs
 * and config only), `read` — filters when files are compared, `net` — the connection, `write`
 * — everything else, also any call nobody classified.
 */
function callKind(name: string, sub: string): 'plain' | 'read' | 'net' | 'write' {
  if (name === 'stash') return sub === 'list' ? 'plain' : sub === 'show' ? 'read' : 'write';
  return PLAIN.has(name) ? 'plain' : READ.has(name) ? 'read' : NET.has(name) ? 'net' : 'write';
}

/** No external diff program and no textconv, whatever the repository's attributes and config say. */
function withoutDiffPrograms(args: string[]): string[] {
  const { at, name, sub } = subcommand(args);
  const patch = name === 'diff' || name === 'show' || name === 'log' || (name === 'stash' && sub === 'show');
  if (!patch) return args;
  const after = at + (name === 'stash' ? 2 : 1);
  return [...args.slice(0, after), '--no-ext-diff', '--no-textconv', ...args.slice(after)];
}

function run(cwd: string, args: string[], timeout = 30_000, extraEnv: Record<string, string> = {}): Promise<ExecResult> {
  return new Promise((resolve) => {
    execFile(
      'git',
      args,
      {
        cwd,
        timeout,
        maxBuffer: 32 * 1024 * 1024,
        // GIT_EDITOR=true: --continue and merges keep the prepared message instead of waiting for an editor
        env: { ...childEnv(), GIT_TERMINAL_PROMPT: '0', GIT_OPTIONAL_LOCKS: '0', GIT_EDITOR: 'true', LC_ALL: 'C', ...extraEnv },
      },
      (err, stdout, stderr) => {
        const code = err ? (typeof (err as any).code === 'number' ? (err as any).code : 1) : 0;
        resolve({ code, stdout: String(stdout), stderr: String(stderr || (err && !stderr ? err.message : '')) });
      },
    );
  });
}

/**
 * Every git the hub runs in a repository. The fixed options (SAFE_GIT_ARGS) go first; a call
 * that compares or changes files, or talks to a remote, first reads what the repository's own
 * config names (repoGuard) and is refused, or runs with it switched off.
 */
async function git(cwd: string, args: string[], timeout = 30_000, extraEnv: Record<string, string> = {}): Promise<ExecResult> {
  const { name, sub } = subcommand(args);
  const kind = callKind(name, sub);
  let off: string[] = [];
  if (kind !== 'plain') {
    const guard = await repoGuard(cwd);
    // a pull also checks files out
    const key = kind === 'read' ? null : kind === 'net' ? (guard.net ?? (name === 'pull' ? guard.write : null)) : guard.write;
    if (guard.fatal) return { code: 1, stdout: '', stderr: guard.fatal };
    if (key) return { code: 1, stdout: '', stderr: blockedMessage(key) };
    off = guard.args;
  }
  return run(cwd, [...SAFE_GIT_ARGS, ...off, ...withoutDiffPrograms(args)], timeout, extraEnv);
}

const op = (r: ExecResult): GitOpResult => ({
  ok: r.code === 0,
  output: (r.stdout + (r.stderr ? (r.stdout ? '\n' : '') + r.stderr : '')).trim(),
});

interface Remote {
  name: string;
  /** Its fetch and push URLs. */
  urls: string[];
}

/** The remotes with their fetch and push URLs. */
async function remotes(cwd: string): Promise<Remote[]> {
  const r = await git(cwd, ['config', '-z', '--get-regexp', '^remote\\..*\\.(url|pushurl)$']);
  const out = new Map<string, string[]>();
  for (const entry of r.stdout.split('\0')) {
    const nl = entry.indexOf('\n');
    const m = nl > 0 ? entry.slice(0, nl).match(/^remote\.(.*)\.(?:url|pushurl)$/) : null;
    const url = entry.slice(nl + 1).trim();
    if (m && url) out.set(m[1]!, [...(out.get(m[1]!) ?? []), url]);
  }
  return [...out].map(([name, urls]) => ({ name, urls }));
}

/** Fetch and push URLs of all remotes. */
const remoteUrls = async (cwd: string): Promise<string[]> => (await remotes(cwd)).flatMap((r) => r.urls);

/**
 * An address the hub fetches from: https / http, ssh (also `git@host:path`) or a local path —
 * not `git://`, not a remote helper (`ext::…`, `anything::…`).
 */
export function fetchable(url: string): boolean {
  if (/^(\/|\.\.?\/|file:\/\/)/.test(url)) return true;
  return !/^git:\/\//i.test(url) && !/^[a-z0-9+.-]+::/i.test(url) && parseRemote(url) !== null;
}

/**
 * Network options: no `ext::` transport and an ssh command from outside the repository —
 * `GIT_SSH_COMMAND` (wins over config by itself), else the user's global / system
 * `core.sshCommand`, else `GIT_SSH`, else plain ssh.
 */
async function networkArgs(cwd: string): Promise<string[]> {
  const args = ['-c', 'protocol.ext.allow=never'];
  if (process.env.GIT_SSH_COMMAND) return args;
  let ssh = '';
  for (const scope of ['--global', '--system']) {
    ssh ||= (await git(cwd, ['config', scope, '--get', 'core.sshCommand'])).stdout.trim();
  }
  return [...args, '-c', `core.sshCommand=${ssh || (process.env.GIT_SSH ? shq(process.env.GIT_SSH) : 'ssh')}`];
}

/** Hosts of all remotes (https and ssh), each once. */
export async function remoteHosts(cwd: string): Promise<string[]> {
  return [...new Set((await remoteUrls(cwd)).map((u) => parseRemote(u)?.host).filter((h): h is string => Boolean(h)))];
}

/** In the repository's config: what the hub wrote as the author (`Name <e-mail>`), so it can take it back. */
const AUTHOR_MARK = 'hubness.author';

/**
 * The commit author of the login the project pushes `origin` with (see authorFor), written to
 * the repository's own config when it differs: commits from the Git panel, the agent and the
 * terminal all carry it. Only a whole author is written (a name and an e-mail), and only when
 * the folder is the repository's top level (a folder inside somebody else's repository is not
 * the project's to configure). What the hub wrote is marked (`hubness.author`): when no login
 * with an author applies any more, it is taken back — unless it was changed by hand since.
 */
export async function syncAuthor(cwd: string, projectId: string | null): Promise<void> {
  syncAuthorSync(cwd, projectId);
}

/** syncAuthor for a start that can't wait (an agent turn): one `git config` call when nothing changed. */
export function syncAuthorSync(cwd: string, projectId: string | null): void {
  if (!existsSync(join(cwd, '.git'))) return;
  const run = (args: string[]) => {
    try {
      return execFileSync('git', [...SAFE_GIT_ARGS, 'config', '--local', ...args], { cwd, env: { ...childEnv(), LC_ALL: 'C' }, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'], timeout: 10_000 });
    } catch {
      return '';
    }
  };
  const now = new Map<string, string>();
  let first: string | undefined;
  for (const entry of run(['-z', '--get-regexp', '^(remote\\..*\\.url|user\\.name|user\\.email|hubness\\.author)$']).split('\0')) {
    const nl = entry.indexOf('\n');
    if (nl < 0) continue;
    now.set(entry.slice(0, nl), entry.slice(nl + 1));
    if (entry.startsWith('remote.')) first ??= entry.slice(nl + 1);
  }
  const origin = now.get('remote.origin.url') ?? first;
  const host = origin ? parseRemote(origin.trim())?.host : null;
  const author = host ? authorFor(projectId ? { project: projectId } : null, host) : null;
  const mark = now.get(AUTHOR_MARK);
  // `--` before the name: a value that starts with "-" is not an option
  const set = (key: string, value: string) => now.get(key) !== value && run(['--', key, value]);
  if (author) {
    set('user.name', author.name);
    set('user.email', author.email);
    set(AUTHOR_MARK, `${author.name} <${author.email}>`);
  } else if (mark !== undefined) {
    if (`${now.get('user.name') ?? ''} <${now.get('user.email') ?? ''}>` === mark) for (const key of ['user.name', 'user.email']) run(['--unset-all', key]);
    run(['--unset-all', AUTHOR_MARK]);
  }
}

/** Fetch / pull / push: with the logins the project uses for the remotes' hosts; an access refusal is recognised. */
async function networkOp(cwd: string, args: string[], projectId: string | null): Promise<GitOpResult> {
  const urls = await remoteUrls(cwd);
  const auth = gitAuthFor(urls, projectId ? { project: projectId } : null);
  const res = op(await git(cwd, [...(await networkArgs(cwd)), ...auth.args, ...args], 120_000, auth.env));
  if (res.ok) return res;
  const hosts = [...new Set(urls.map((u) => parseRemote(u)?.host).filter((h): h is string => Boolean(h)))];
  const problem = authProblem(res.output, hosts);
  return problem ? { ...res, auth: problem } : res;
}

export async function isRepo(cwd: string): Promise<boolean> {
  const r = await git(cwd, ['rev-parse', '--is-inside-work-tree']);
  return r.code === 0 && r.stdout.trim() === 'true';
}

export async function status(cwd: string): Promise<GitStatus> {
  const empty: GitStatus = {
    isRepo: false,
    branch: null,
    upstream: null,
    ahead: 0,
    behind: 0,
    detached: false,
    files: [],
    state: null,
    stashes: 0,
  };
  const r = await git(cwd, ['status', '--porcelain=v2', '--branch', '-z', '--untracked-files=all']);
  if (r.code !== 0) return empty;
  const [gitDir, stash] = await Promise.all([git(cwd, ['rev-parse', '--absolute-git-dir']), git(cwd, ['stash', 'list', '--format=%gd'])]);
  const st: GitStatus = { ...empty, isRepo: true, state: repoState(gitDir.stdout.trim()), stashes: stash.stdout.split('\n').filter(Boolean).length };
  const parts = r.stdout.split('\0');
  for (let i = 0; i < parts.length; i++) {
    const line = parts[i];
    if (!line) continue;
    if (line.startsWith('# branch.head ')) {
      const h = line.slice(14);
      st.detached = h === '(detached)';
      st.branch = st.detached ? null : h;
    } else if (line.startsWith('# branch.upstream ')) st.upstream = line.slice(18);
    else if (line.startsWith('# branch.ab ')) {
      const m = line.match(/\+(\d+) -(\d+)/);
      if (m) (st.ahead = Number(m[1])), (st.behind = Number(m[2]));
    } else if (line.startsWith('1 ')) {
      const f = line.split(' ');
      st.files.push(file(f[1], f.slice(8).join(' ')));
    } else if (line.startsWith('2 ')) {
      const f = line.split(' ');
      const g = file(f[1], f.slice(9).join(' '));
      g.from = parts[++i];
      st.files.push(g);
    } else if (line.startsWith('u ')) {
      const f = line.split(' ');
      st.files.push({ ...file(f[1], f.slice(10).join(' ')), conflicted: true });
    } else if (line.startsWith('? ')) {
      st.files.push({ path: line.slice(2), index: ' ', worktree: '?', untracked: true, conflicted: false });
    }
  }
  return st;
}

/** Half-done operation, from the marker files git leaves in .git. */
function repoState(gitDir: string): GitRepoState | null {
  if (!gitDir) return null;
  const has = (f: string) => existsSync(join(gitDir, f));
  if (has('rebase-merge') || has('rebase-apply')) return 'rebase';
  if (has('MERGE_HEAD')) return 'merge';
  if (has('CHERRY_PICK_HEAD')) return 'cherry-pick';
  if (has('REVERT_HEAD')) return 'revert';
  return null;
}

function file(xy: string, path: string): GitFile {
  const norm = (c: string) => (c === '.' ? ' ' : c);
  return { path, index: norm(xy[0]), worktree: norm(xy[1]), untracked: false, conflicted: false };
}

/** Unified diff of a single file or of all changes. */
export async function diff(cwd: string, opts: { path?: string; staged?: boolean; untracked?: boolean }): Promise<string> {
  if (opts.path && opts.untracked) {
    const r = await git(cwd, ['diff', '--no-index', '--no-color', '--', '/dev/null', opts.path]);
    return r.stdout; // exit code 1 means "there are differences"
  }
  const args = ['diff', '--no-color', '--no-ext-diff'];
  if (opts.staged) args.push('--cached');
  if (opts.path) args.push('--', opts.path);
  const r = await git(cwd, args);
  return r.stdout;
}

export async function branches(cwd: string): Promise<GitBranch[]> {
  const r = await git(cwd, [
    'for-each-ref',
    '--sort=-committerdate',
    '--format=%(refname)%00%(refname:short)%00%(HEAD)%00%(upstream:short)%00%(committerdate:relative)',
    'refs/heads',
    'refs/remotes',
  ]);
  if (r.code !== 0) return [];
  return r.stdout
    .split('\n')
    .filter(Boolean)
    .map((l) => l.split('\0'))
    .filter(([ref]) => !ref.endsWith('/HEAD'))
    .map(([ref, name, head, upstream, date]) => ({
      name,
      current: head === '*',
      remote: ref.startsWith('refs/remotes/'),
      upstream: upstream || null,
      lastCommit: date,
    }));
}

export async function log(cwd: string, limit = 150, all = true): Promise<GitLogResponse> {
  const S = '\x1f';
  const r = await git(cwd, [
    'log',
    ...(all ? ['--all'] : []),
    '--topo-order',
    '--date=relative',
    `--format=%H${S}%h${S}%P${S}%s${S}%an${S}%ad${S}%D`,
    '-n',
    String(limit + 1),
  ]);
  if (r.code !== 0) return { commits: [], more: false };
  const commits = r.stdout
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      const [hash = '', short = '', parents = '', subject = '', author = '', date = '', refs = ''] = line.split(S);
      return { hash, short, parents: parents.split(' ').filter(Boolean), subject, author, date, refs: refs ? refs.split(', ') : [] };
    });
  return { commits: commits.slice(0, limit), more: commits.length > limit };
}

/** Patch of one commit (first parent for merges) or one stash entry. */
export async function show(cwd: string, rev: string): Promise<string> {
  if (!validRev(rev)) return '';
  const r = rev.startsWith('stash@')
    ? await git(cwd, ['stash', 'show', '-p', '--include-untracked', '--no-color', rev])
    : await git(cwd, ['show', '--format=', '--no-color', '--diff-merges=first-parent', rev]);
  return r.stdout;
}

export async function stashes(cwd: string): Promise<GitStash[]> {
  const S = '\x1f';
  const r = await git(cwd, ['stash', 'list', `--format=%gd${S}%gs${S}%cr`]);
  if (r.code !== 0) return [];
  return r.stdout
    .split('\n')
    .filter(Boolean)
    .map((l) => {
      const [ref = '', message = '', date = ''] = l.split(S);
      return { ref, message: message.replace(/^On [^:]+: /, ''), date };
    });
}

/** Branch / commit / stash names from the UI: no options, no shell-ish characters. */
export const validRev = (rev: string) => /^[\w./@{}^~-]{1,200}$/.test(rev) && !rev.startsWith('-') && !rev.includes('..');
const bad = (what: string): GitOpResult => ({ ok: false, output: `Invalid ${what}` });

const CONTINUE: Record<GitRepoState, string> = { merge: 'merge', rebase: 'rebase', 'cherry-pick': 'cherry-pick', revert: 'revert' };

export const ops = {
  /** Every remote with an address the hub fetches from (see fetchable); the others are left out. */
  async fetch(cwd: string, projectId: string | null = null): Promise<GitOpResult> {
    const names = (await remotes(cwd)).filter((r) => !r.name.startsWith('-') && r.urls.every(fetchable)).map((r) => r.name);
    if (!names.length) return { ok: true, output: '' };
    return networkOp(cwd, ['fetch', '--prune', '--multiple', ...names], projectId);
  },
  pull: (cwd: string, projectId: string | null = null) => networkOp(cwd, ['pull', '--ff-only'], projectId),
  async push(cwd: string, projectId: string | null = null) {
    const st = await status(cwd);
    if (!st.branch) return { ok: false, output: 'Detached HEAD — nothing to push' };
    if (st.upstream) return networkOp(cwd, ['push'], projectId);
    return networkOp(cwd, ['push', '-u', 'origin', st.branch], projectId);
  },
  async commit(cwd: string, message: string, all: boolean, projectId: string | null = null) {
    if (!message.trim()) return { ok: false, output: 'Empty commit message' };
    await syncAuthor(cwd, projectId);
    if (all) {
      const a = await git(cwd, ['add', '-A']);
      if (a.code !== 0) return op(a);
    }
    return op(await git(cwd, ['commit', '-m', message]));
  },
  stage: async (cwd: string, paths: string[]) => op(await git(cwd, ['add', '--', ...paths])),
  async unstage(cwd: string, paths: string[]) {
    const r = await git(cwd, ['restore', '--staged', '--', ...paths]);
    if (r.code === 0) return op(r);
    // repo without commits — no HEAD yet
    return op(await git(cwd, ['rm', '--cached', '-r', '--quiet', '--', ...paths]));
  },
  async checkout(cwd: string, branch: string, create: boolean) {
    if (!validRev(branch)) return bad('branch');
    if (create) return op(await git(cwd, ['switch', '-c', branch]));
    const remote = branch.match(/^([^/]+)\/(.+)$/);
    if (remote) {
      const local = await git(cwd, ['rev-parse', '--verify', '--quiet', `refs/heads/${remote[2]}`]);
      const isRemote = await git(cwd, ['rev-parse', '--verify', '--quiet', `refs/remotes/${branch}`]);
      if (local.code !== 0 && isRemote.code === 0) return op(await git(cwd, ['switch', '--track', branch]));
    }
    return op(await git(cwd, ['switch', branch]));
  },
  async branchAt(cwd: string, name: string, rev: string) {
    if (!validRev(name) || !validRev(rev)) return bad('branch or commit');
    return op(await git(cwd, ['switch', '-c', name, rev]));
  },
  async deleteBranch(cwd: string, branch: string, force: boolean) {
    if (!validRev(branch)) return bad('branch');
    return op(await git(cwd, ['branch', force ? '-D' : '-d', branch]));
  },
  async merge(cwd: string, branch: string, noFf: boolean) {
    if (!validRev(branch)) return bad('branch');
    return op(await git(cwd, ['merge', '--no-edit', ...(noFf ? ['--no-ff'] : []), branch], 120_000));
  },
  async rebase(cwd: string, onto: string) {
    if (!validRev(onto)) return bad('branch');
    return op(await git(cwd, ['rebase', onto], 120_000));
  },
  async reset(cwd: string, rev: string, mode: 'soft' | 'mixed' | 'hard') {
    if (!validRev(rev)) return bad('commit');
    if (!['soft', 'mixed', 'hard'].includes(mode)) return bad('mode');
    return op(await git(cwd, ['reset', `--${mode}`, rev]));
  },
  async cherryPick(cwd: string, rev: string) {
    if (!validRev(rev)) return bad('commit');
    return op(await git(cwd, ['cherry-pick', rev]));
  },
  async revert(cwd: string, rev: string) {
    if (!validRev(rev)) return bad('commit');
    return op(await git(cwd, ['revert', '--no-edit', rev]));
  },
  /** Continue or abort whatever operation is half-done. */
  async proceed(cwd: string, action: 'continue' | 'abort') {
    const st = await status(cwd);
    if (!st.state) return { ok: false, output: 'Nothing in progress' };
    if (action === 'continue' && st.files.some((f) => f.conflicted)) return { ok: false, output: 'Resolve and stage all conflicted files first' };
    return op(await git(cwd, [CONTINUE[st.state], `--${action}`], 120_000));
  },
  /** Throw away local changes of files: tracked ones back to HEAD, untracked ones deleted. */
  async discard(cwd: string, paths: string[]) {
    const st = await status(cwd);
    const set = new Set(paths);
    const untracked = st.files.filter((f) => set.has(f.path) && f.untracked).map((f) => f.path);
    const tracked = paths.filter((p) => !untracked.includes(p));
    if (tracked.length) {
      const r = await git(cwd, ['restore', '--source=HEAD', '--staged', '--worktree', '--', ...tracked]);
      if (r.code !== 0) return op(r);
    }
    if (untracked.length) return op(await git(cwd, ['clean', '-f', '-q', '--', ...untracked]));
    return { ok: true, output: '' };
  },
  async stashPush(cwd: string, message: string, untracked: boolean) {
    return op(await git(cwd, ['stash', 'push', ...(untracked ? ['--include-untracked'] : []), ...(message.trim() ? ['-m', message.trim()] : [])]));
  },
  async stash(cwd: string, action: 'apply' | 'pop' | 'drop', ref: string) {
    if (!/^stash@\{\d+\}$/.test(ref)) return bad('stash');
    return op(await git(cwd, ['stash', action, ref]));
  },
};

/** Repository info: remote origin, current branch, default branch (origin/HEAD, else main/master). */
export async function repoBasics(cwd: string): Promise<{ isRepo: boolean; remoteUrl: string | null; branch: string | null; defaultBranch: string | null }> {
  if (!(await isRepo(cwd))) return { isRepo: false, remoteUrl: null, branch: null, defaultBranch: null };
  const [remote, branch, head] = await Promise.all([
    git(cwd, ['remote', 'get-url', 'origin']),
    git(cwd, ['symbolic-ref', '--quiet', '--short', 'HEAD']),
    git(cwd, ['symbolic-ref', '--quiet', '--short', 'refs/remotes/origin/HEAD']),
  ]);
  let defaultBranch = head.code === 0 ? head.stdout.trim().replace(/^origin\//, '') : null;
  if (!defaultBranch) {
    for (const b of ['main', 'master']) {
      const r = await git(cwd, ['rev-parse', '--verify', '--quiet', `refs/heads/${b}`]);
      if (r.code === 0) {
        defaultBranch = b;
        break;
      }
    }
  }
  return {
    isRepo: true,
    remoteUrl: remote.code === 0 ? remote.stdout.trim() || null : null,
    branch: branch.code === 0 ? branch.stdout.trim() || null : null,
    defaultBranch,
  };
}

