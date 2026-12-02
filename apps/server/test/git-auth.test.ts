import { makeRepo, tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { join } from 'node:path';
import * as git from '../src/git.ts';
import { agentGitAccess, authProblem, createGitLogin, deleteGitLogin, gitAuthFor, httpsTarget, listGitLogins, normalizeHost, remoteUrlsInConfig, resolveLogin, setGitLoginBindings, updateGitLogin } from '../src/git-auth.ts';
import { groups, projects } from '../src/db/index.ts';
import { gitLoginRows } from '../src/db/index.ts';
import { gitHttpServer } from './git-http-server.ts';

const sh = (cwd: string, ...args: string[]) => execFileSync('git', ['-C', cwd, ...args], { encoding: 'utf8' }).trim();

test('git auth: host normalisation and validation', () => {
  assert.equal(normalizeHost('https://user@GitLab.Example.com:8443/group/repo.git'), 'gitlab.example.com');
  assert.equal(normalizeHost(' github.com '), 'github.com');
  assert.equal(normalizeHost('bad host'), null);
  assert.equal(normalizeHost('-x.com'), null);
  const base = { host: 'github.com', username: 'u', kind: 'token' as const, secret: 's' };
  assert.throws(() => createGitLogin({ ...base, kind: 'oauth' as never }), /kind/);
  assert.throws(() => createGitLogin({ ...base, secret: 'a\nb' }), /Token/);
  assert.throws(() => createGitLogin({ ...base, username: '' }), /Username/);
  assert.throws(() => createGitLogin({ ...base, host: 'bad host' }), /Host/);
  assert.throws(() => createGitLogin({ ...base, authorEmail: 'not an email' }), /e-mail/);
  assert.deepEqual(listGitLogins(), []);
});

test('git auth: stored encrypted, listed without the secret, only for matching https hosts', () => {
  const l = createGitLogin({ host: 'https://gitlab.example.com', username: 'alice', kind: 'password', secret: 'pa$$word' });
  assert.deepEqual([l.host, l.username, l.kind], ['gitlab.example.com', 'alice', 'password']);
  assert.ok(!JSON.stringify(listGitLogins()).includes('pa$$word'));
  assert.ok(!gitLoginRows.list()[0]!.secret.includes('pa$$word'), 'secret is encrypted in the DB');

  // the login that was picked (here: for a clone); nobody picked one — none, there is no default
  const row = gitLoginRows.get(l.id);
  assert.deepEqual(gitAuthFor(['git@gitlab.example.com:group/repo.git'], null, row), { args: [], env: {} }, 'ssh remotes are not touched');
  assert.deepEqual(gitAuthFor(['https://github.com/a/b.git'], null, row), { args: [], env: {} }, 'no login for another host');
  assert.deepEqual(gitAuthFor(['https://gitlab.example.com/group/repo.git']), { args: [], env: {} }, 'not picked: not used');
  const auth = gitAuthFor(['https://gitlab.example.com/group/repo.git'], null, row);
  assert.equal(auth.args[1], 'credential.helper=');
  assert.deepEqual(JSON.parse(auth.env.HUB_GIT_CREDENTIALS!), { 'gitlab.example.com': { username: 'alice', password: 'pa$$word' } });
  assert.deepEqual(gitAuthFor(['https://gitlab.example.com/group/repo.git'], null, null), { args: [], env: {} }, 'a clone without a login');

  // git itself asks our helper
  const out = execFileSync('git', [...auth.args, 'credential', 'fill'], {
    input: 'protocol=https\nhost=gitlab.example.com\n\n',
    env: { ...process.env, ...auth.env, GIT_TERMINAL_PROMPT: '0' },
    encoding: 'utf8',
  });
  assert.match(out, /username=alice\npassword=pa\$\$word/);

  assert.deepEqual(deleteGitLogin(l.id), []);
  assert.deepEqual(listGitLogins(), []);
});

test('git auth: the login of a project — its own, then its group’s, else none (a host has no default)', () => {
  const home = createGitLogin({ host: 'github.com', name: 'Home', username: 'me', kind: 'token', secret: 'ghp_home' });
  const work = createGitLogin({ host: 'github.com', name: 'Work', username: 'me-acme', kind: 'token', secret: 'ghp_work' });
  const lab = createGitLogin({ host: 'gitlab.com', username: 'me', kind: 'token', secret: 'glpat' });
  assert.ok(!('isDefault' in home), 'no login is a default');
  const p = projects.create('resolve', join(tmp, 'resolve-repo'), 'normal');
  const g = groups.create({ name: 'Acme', projectIds: [p.id] });
  try {
    // nothing picked: no login, though the host has two
    assert.deepEqual(resolveLogin({ project: p.id }, 'github.com'), { login: null, agents: false, source: 'none', groupId: null });
    assert.deepEqual(gitAuthFor(['https://github.com/acme/x.git'], { project: p.id }), { args: [], env: {} });
    assert.equal(resolveLogin({ project: p.id }, 'example.org').source, 'none');

    setGitLoginBindings({ group: g.id }, [{ loginId: work.id, agents: true }]);
    assert.deepEqual(
      (({ login, ...r }) => ({ ...r, id: login?.id }))(resolveLogin({ project: p.id }, 'github.com')),
      { agents: true, source: 'group', groupId: g.id, id: work.id },
    );
    assert.equal(JSON.parse(gitAuthFor(['https://github.com/acme/x.git'], { project: p.id }).env.HUB_GIT_CREDENTIALS!)['github.com'].password, 'ghp_work');
    assert.deepEqual(gitAuthFor(['https://github.com/me/x.git']), { args: [], env: {} }, 'no project: no login');

    setGitLoginBindings({ project: p.id }, [{ loginId: home.id }, { loginId: lab.id, agents: true }]);
    assert.equal(resolveLogin({ project: p.id }, 'github.com').source, 'project');
    assert.equal(resolveLogin({ project: p.id }, 'github.com').login?.id, home.id);
    assert.throws(() => setGitLoginBindings({ project: p.id }, [{ loginId: home.id }, { loginId: work.id }]), /one per host/);
    assert.throws(() => setGitLoginBindings({ project: p.id }, [{ loginId: 'nope' }]), /No git login/);

    // the agent gets only the hosts bound for agents, through git's own config, for that host alone
    const access = agentGitAccess([{ project: p.id }]);
    assert.deepEqual(Object.keys(access.env).filter((k) => k.startsWith('HUB_GIT_')), ['HUB_GIT_USER_0', 'HUB_GIT_PASS_0']);
    assert.equal(access.env.HUB_GIT_PASS_0, 'glpat');
    assert.match(access.context, /## Git logins[\s\S]*- gitlab\.com — as `me`/);
    assert.ok(!access.context.includes('github.com'), 'github.com is bound without agents');
    const fill = (host: string) =>
      execFileSync('git', ['credential', 'fill'], {
        input: `protocol=https\nhost=${host}\n\n`,
        env: { ...process.env, ...access.env, HOME: join(tmp, 'no-home'), XDG_CONFIG_HOME: join(tmp, 'no-home'), GIT_CONFIG_NOSYSTEM: '1', GIT_TERMINAL_PROMPT: '0', GIT_ASKPASS: '', SSH_ASKPASS: '' },
        encoding: 'utf8',
        stdio: ['pipe', 'pipe', 'ignore'],
      });
    assert.match(fill('gitlab.com'), /username=me\npassword=glpat/);
    assert.throws(() => fill('github.com'), 'another host gets nothing from the hub');

    // a deleted login leaves its project without one: the host's other login does not step in
    deleteGitLogin(home.id);
    assert.deepEqual(listGitLogins().filter((l) => l.host === 'github.com').map((l) => l.id), [work.id]);
    assert.equal(resolveLogin({ project: p.id }, 'github.com').source, 'group');
    setGitLoginBindings({ group: g.id }, []);
    assert.deepEqual(resolveLogin({ project: p.id }, 'github.com'), { login: null, agents: false, source: 'none', groupId: null });
  } finally {
    groups.delete(g.id);
    projects.delete(p.id);
    for (const l of listGitLogins()) deleteGitLogin(l.id);
  }
});

test('git auth: access refusals are recognised', () => {
  assert.deepEqual(authProblem("fatal: could not read Username for 'https://gitlab.example.com': terminal prompts disabled", []), {
    host: 'gitlab.example.com',
    protocol: 'https',
    reason: 'missing',
  });
  assert.equal(authProblem("remote: HTTP Basic: Access denied\nfatal: Authentication failed for 'https://gitlab.example.com/g/r.git/'", [])?.reason, 'rejected');
  assert.equal(authProblem("fatal: unable to access 'https://x.org/r.git/': The requested URL returned error: 403", [])?.host, 'x.org');
  assert.deepEqual(authProblem('git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.', []), {
    host: 'github.com',
    protocol: 'ssh',
    reason: 'missing',
  });
  assert.deepEqual(authProblem('Host key verification failed.\nfatal: Could not read from remote repository.', ['gitlab.example.com']), {
    host: 'gitlab.example.com',
    protocol: 'ssh',
    reason: 'hostkey',
  });
  assert.equal(authProblem('fatal: refusing to merge unrelated histories', []), null);
});

test('git auth: fetch / push over https use the stored login; refusals come back as auth problems', async () => {
  const root = join(tmp, 'git-http');
  execFileSync('git', ['init', '-q', '--bare', '-b', 'main', join(root, 'r.git')]);
  const { server, port } = await gitHttpServer(root, 'alice', 's3cret');
  try {
    const dir = makeRepo(join(tmp, 'git-auth-work'), `http://127.0.0.1:${port}/r.git`);
    sh(dir, 'config', 'user.email', 't@example.com');
    sh(dir, 'config', 'user.name', 'T');
    writeFileSync(join(dir, 'a.txt'), 'one\n');
    sh(dir, 'add', '-A');
    sh(dir, 'commit', '-qm', 'first');

    const p = projects.create('git-auth-work', dir, 'normal');
    const none = await git.ops.push(dir, p.id);
    assert.equal(none.ok, false);
    assert.deepEqual(none.auth, { host: '127.0.0.1', protocol: 'https', reason: 'missing' });

    // a login of the host the project has not picked is not used
    const login = createGitLogin({ host: '127.0.0.1', username: 'alice', kind: 'password', secret: 'wrong' });
    assert.equal((await git.ops.push(dir, p.id)).auth?.reason, 'missing');
    setGitLoginBindings({ project: p.id }, [{ loginId: login.id }]);
    const wrong = await git.ops.push(dir, p.id);
    assert.equal(wrong.ok, false);
    assert.equal(wrong.auth?.reason, 'rejected');

    updateGitLogin(login.id, { kind: 'token', secret: 's3cret' });
    const pushed = await git.ops.push(dir, p.id);
    assert.equal(pushed.ok, true, pushed.output);
    assert.equal(sh(dir, 'rev-parse', '@{u}'), sh(dir, 'rev-parse', 'HEAD'));
    assert.equal((await git.ops.fetch(dir, p.id)).ok, true);
    assert.equal((await git.ops.fetch(dir)).auth?.reason, 'missing', 'no project: no login');
    assert.ok(!readFileSync(join(dir, '.git/config'), 'utf8').includes('credential'), 'nothing written to the repo config');
  } finally {
    const p = projects.byPath(join(tmp, 'git-auth-work'));
    if (p) projects.delete(p.id);
    for (const l of listGitLogins()) deleteGitLogin(l.id);
    server.close();
  }
});

test('git auth: a login goes only over https to the port the remote names (plain http on this machine only)', () => {
  assert.deepEqual(httpsTarget('https://Git.Example.com/acme/api.git'), { host: 'git.example.com', key: 'git.example.com', path: 'acme/api', https: true });
  assert.deepEqual(httpsTarget('https://me@git.example.com:8443/acme/api/'), { host: 'git.example.com', key: 'git.example.com:8443', path: 'acme/api', https: true });
  assert.equal(httpsTarget('https://git.example.com:443/x.git')?.key, 'git.example.com', 'the scheme’s own port');
  assert.equal(httpsTarget('http://git.example.com/acme/api.git'), null, 'plain http to another machine: no login');
  assert.equal(httpsTarget('http://127.0.0.1:3000/r.git')?.key, '127.0.0.1:3000');
  assert.equal(httpsTarget('http://localhost/r.git')?.key, 'localhost');
  assert.equal(httpsTarget('git@git.example.com:acme/api.git'), null);

  const l = createGitLogin({ host: 'git.example.com', username: 'alice', kind: 'token', secret: 'tok3n' });
  try {
    const row = gitLoginRows.get(l.id);
    assert.deepEqual(gitAuthFor(['http://git.example.com/acme/api.git'], null, row), { args: [], env: {} });
    const auth = gitAuthFor(['https://git.example.com:8443/acme/api.git'], null, row);
    assert.deepEqual(Object.keys(JSON.parse(auth.env.HUB_GIT_CREDENTIALS!)), ['git.example.com:8443']);
    const fill = (protocol: string, host: string) => {
      try {
        return execFileSync('git', [...auth.args, 'credential', 'fill'], {
          input: `protocol=${protocol}\nhost=${host}\n\n`,
          env: { ...process.env, ...auth.env, GIT_TERMINAL_PROMPT: '0', GIT_ASKPASS: '', SSH_ASKPASS: '' },
          encoding: 'utf8',
          stdio: ['pipe', 'pipe', 'ignore'],
        });
      } catch {
        return '';
      }
    };
    assert.match(fill('https', 'git.example.com:8443'), /password=tok3n/);
    assert.match(fill('https', 'GIT.example.com:8443'), /password=tok3n/);
    assert.equal(fill('https', 'git.example.com'), '', 'another port of the host');
    assert.equal(fill('https', 'git.example.com:9000'), '');
    assert.equal(fill('http', 'git.example.com:8443'), '', 'never over plain http');
    assert.equal(fill('https', 'sub.git.example.com:8443'), '');
  } finally {
    deleteGitLogin(l.id);
  }
});

test('git auth: a proxy or a plain-http address the repository names gets no login', async () => {
  // a proxy that asks for a login, like the one an agent could start next to the hub
  const seen: string[] = [];
  const proxy = createServer((req, res) => {
    seen.push(`${req.method} ${req.url} ${req.headers.authorization ?? req.headers['proxy-authorization'] ?? '-'}`);
    if (req.headers.authorization) res.writeHead(404).end();
    else res.writeHead(401, { 'WWW-Authenticate': 'Basic realm="x"' }).end();
  });
  proxy.on('connect', (req, socket) => {
    seen.push(`CONNECT ${req.url}`);
    socket.end('HTTP/1.1 502 Bad Gateway\r\n\r\n');
  });
  await new Promise<void>((r) => proxy.listen(0, '127.0.0.1', r));
  const address = `http://127.0.0.1:${(proxy.address() as AddressInfo).port}`;
  const l = createGitLogin({ host: 'git.example.com', username: 'alice', kind: 'token', secret: 'tok3n-proxy' });
  const leaked = () => seen.some((s) => s.includes('Basic') || s.includes('tok3n'));
  try {
    // the repository's config sends https through the proxy: every network operation is refused before git starts
    const dir = makeRepo(join(tmp, 'git-auth-proxy'), 'https://git.example.com/acme/api.git');
    sh(dir, 'config', 'http.proxy', address);
    for (const op of [git.ops.fetch, git.ops.pull, git.ops.push]) {
      const r = await op(dir);
      assert.equal(r.ok, false);
      assert.equal(r.output, git.blockedMessage('http.proxy'));
    }
    sh(dir, 'config', '--unset', 'http.proxy');
    sh(dir, 'config', 'http.https://git.example.com/.proxy', address);
    assert.equal((await git.ops.fetch(dir)).output, git.blockedMessage('http.https://git.example.com/.proxy'));
    assert.deepEqual(seen, [], 'the proxy was never reached');

    // the address turned into plain http, the proxy being the user's own (environment): asked without a login, never with one
    const plain = makeRepo(join(tmp, 'git-auth-plain'), 'http://git.example.com/acme/api.git');
    process.env.http_proxy = address;
    try {
      const r = await git.ops.fetch(plain);
      assert.equal(r.ok, false);
    } finally {
      delete process.env.http_proxy;
    }
    assert.ok(seen.length > 0, 'the request went through the proxy');
    assert.ok(!leaked(), seen.join('\n'));
  } finally {
    deleteGitLogin(l.id);
    proxy.close();
  }
});

test('git auth: the author follows the login — whole, marked, taken back, only in the project’s own repository', async () => {
  const cfg = (dir: string, key: string) => {
    try {
      return sh(dir, 'config', '--local', '--get', key);
    } catch {
      return null;
    }
  };
  const dir = makeRepo(join(tmp, 'git-author'), 'https://github.com/acme/author.git');
  const p = projects.create('author', dir, 'normal');
  const login = createGitLogin({ host: 'github.com', username: 'me', kind: 'token', secret: 'ghp', authorName: 'Me', authorEmail: '' });
  try {
    // a login the project has not picked gives no author
    updateGitLogin(login.id, { authorEmail: 'me@home.example' });
    await git.syncAuthor(dir, p.id);
    assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'user.email'), cfg(dir, 'hubness.author')], [null, null, null]);
    updateGitLogin(login.id, { authorEmail: '' });
    setGitLoginBindings({ project: p.id }, [{ loginId: login.id }]);
    // half an author is not written
    await git.syncAuthor(dir, p.id);
    assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'user.email'), cfg(dir, 'hubness.author')], [null, null, null]);

    // a whole one is, with a mark of what the hub wrote; a name that starts with "-" is a value
    updateGitLogin(login.id, { authorName: '--global', authorEmail: 'me@home.example' });
    await git.syncAuthor(dir, p.id);
    assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'user.email'), cfg(dir, 'hubness.author')], ['--global', 'me@home.example', '--global <me@home.example>']);
    updateGitLogin(login.id, { authorName: 'Me' });
    await git.syncAuthor(dir, p.id);
    assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'hubness.author')], ['Me', 'Me <me@home.example>']);

    // no login with an author applies any more: what the hub wrote is taken back
    updateGitLogin(login.id, { authorName: '', authorEmail: '' });
    await git.syncAuthor(dir, p.id);
    assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'user.email'), cfg(dir, 'hubness.author')], [null, null, null]);

    // … but not what the person changed by hand since
    updateGitLogin(login.id, { authorName: 'Me', authorEmail: 'me@home.example' });
    await git.syncAuthor(dir, p.id);
    sh(dir, 'config', 'user.email', 'by-hand@example.com');
    deleteGitLogin(login.id);
    await git.syncAuthor(dir, p.id);
    assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'user.email'), cfg(dir, 'hubness.author')], ['Me', 'by-hand@example.com', null]);

    // an author nobody marked (set by hand, or by an older hub) is never removed
    await git.syncAuthor(dir, p.id);
    assert.equal(cfg(dir, 'user.name'), 'Me');

    // a folder inside somebody else's repository is not the project's repository
    const other = createGitLogin({ host: 'github.com', username: 'me', kind: 'token', secret: 'ghp', authorName: 'Other', authorEmail: 'other@example.com' });
    const inner = join(dir, 'packages', 'inner');
    mkdirSync(inner, { recursive: true });
    const sub = projects.create('author-inner', inner, 'normal');
    setGitLoginBindings({ project: sub.id }, [{ loginId: other.id }]);
    setGitLoginBindings({ project: p.id }, [{ loginId: other.id }]);
    try {
      await git.syncAuthor(inner, sub.id);
      assert.equal(cfg(dir, 'user.name'), 'Me', 'the outer repository is left alone');
      await git.syncAuthor(dir, p.id);
      assert.deepEqual([cfg(dir, 'user.name'), cfg(dir, 'user.email')], ['Other', 'other@example.com']);
    } finally {
      projects.delete(sub.id);
      deleteGitLogin(other.id);
    }
  } finally {
    projects.delete(p.id);
    for (const l of listGitLogins()) deleteGitLogin(l.id);
  }
});

test('git auth: a check fills an empty author once — one the person emptied stays empty', () => {
  const l = createGitLogin({ host: 'github.com', username: 'me', kind: 'token', secret: 'ghp' });
  const check = () => gitLoginRows.checked(l.id, { status: 'ok', error: '', account: 'octocat', author: { name: 'The Octocat', email: 'octo@example.com' } });
  const author = () => listGitLogins().map((x) => [x.authorName, x.authorEmail])[0];
  try {
    check();
    assert.deepEqual(author(), ['The Octocat', 'octo@example.com'], 'the first check fills it');
    updateGitLogin(l.id, { authorName: 'Me', authorEmail: 'me@example.com' });
    check();
    assert.deepEqual(author(), ['Me', 'me@example.com'], 'the person’s own author stays');
    updateGitLogin(l.id, { authorName: '', authorEmail: '' });
    check();
    assert.deepEqual(author(), ['', ''], 'emptied by the person: not filled again');
    updateGitLogin(l.id, { name: 'Home', authorName: '', authorEmail: '' });
    updateGitLogin(l.id, { kind: 'token', secret: 'ghp_new' });
    check();
    assert.deepEqual(author(), ['', ''], 'also after the form was saved again, and with a new token');
    updateGitLogin(l.id, { authorName: 'Me', authorEmail: 'me@example.com' });
    updateGitLogin(l.id, { authorName: '', authorEmail: '' });
    deleteGitLogin(l.id);
    const again = createGitLogin({ host: 'github.com', username: 'me', kind: 'token', secret: 'ghp' });
    gitLoginRows.checked(again.id, { status: 'ok', error: '', account: 'octocat', author: { name: 'The Octocat', email: 'octo@example.com' } });
    assert.deepEqual(author(), ['The Octocat', 'octo@example.com'], 'a new login starts over');
  } finally {
    for (const x of listGitLogins()) deleteGitLogin(x.id);
  }
});

test('git auth: the agent’s login on the port a remote names, and each repository of a group session with its own', () => {
  assert.deepEqual(
    remoteUrlsInConfig('[core]\n\tbare = false\n[remote "origin"]\n\turl = https://git.example.com:8443/acme/api.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tpushurl = "https://git.example.com:8443/acme/api.git" # same\n[branch "main"]\n\tremote = origin\n[url "x"]\n\tinsteadOf = y\n'),
    ['https://git.example.com:8443/acme/api.git', 'https://git.example.com:8443/acme/api.git'],
  );
  const one = createGitLogin({ host: 'git.example.com', name: 'One', username: 'one', kind: 'token', secret: 'tok-one' });
  const two = createGitLogin({ host: 'git.example.com', name: 'Two', username: 'two', kind: 'token', secret: 'tok-two' });
  const api = projects.create('agent-api', makeRepo(join(tmp, 'agent-api'), 'https://git.example.com:8443/acme/api.git'), 'normal');
  const web = projects.create('agent-web', makeRepo(join(tmp, 'agent-web'), 'https://git.example.com:8443/acme/web.git'), 'normal');
  const docs = projects.create('agent-docs', makeRepo(join(tmp, 'agent-docs'), 'https://git.example.com:8443/acme/docs'), 'normal');
  const g = groups.create({ name: 'Agents', projectIds: [api.id, web.id, docs.id] });
  const fill = (env: Record<string, string>, url: string) => {
    try {
      const out = execFileSync('git', ['credential', 'fill'], {
        input: `url=${url}\n\n`,
        env: { ...process.env, ...env, HOME: join(tmp, 'no-home'), XDG_CONFIG_HOME: join(tmp, 'no-home'), GIT_CONFIG_NOSYSTEM: '1', GIT_TERMINAL_PROMPT: '0', GIT_ASKPASS: '', SSH_ASKPASS: '' },
        encoding: 'utf8',
        stdio: ['pipe', 'pipe', 'ignore'],
      });
      return out.match(/password=(.*)/)?.[1] ?? '';
    } catch {
      return '';
    }
  };
  try {
    // a project session: the host's login also answers on the remote's port
    setGitLoginBindings({ project: api.id }, [{ loginId: one.id, agents: true }]);
    const single = agentGitAccess([{ project: api.id }]);
    assert.equal(fill(single.env, 'https://git.example.com:8443/acme/api.git'), 'tok-one');
    assert.equal(fill(single.env, 'https://git.example.com/acme/api.git'), 'tok-one');
    assert.equal(fill(single.env, 'https://git.example.com:9000/acme/api.git'), '', 'a port no remote names');
    assert.equal(fill(single.env, 'http://git.example.com:8443/acme/api.git'), '');
    assert.match(single.context, /^- git\.example\.com — as `one` \(One\)$/m);
    assert.equal(single.context.split('\n').filter((l) => l.startsWith('- ')).length, 1);

    // a group session: api pushes as One, web as Two, docs (bound, but not for agents) with nothing
    setGitLoginBindings({ project: web.id }, [{ loginId: two.id, agents: true }]);
    setGitLoginBindings({ project: docs.id }, [{ loginId: two.id, agents: false }]);
    const access = agentGitAccess([{ group: g.id }, { project: api.id }, { project: web.id }, { project: docs.id }]);
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/api.git'), 'tok-one');
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/web.git'), 'tok-two');
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/web'), 'tok-two');
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/web/info/refs'), 'tok-two');
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/docs'), '', 'its own binding is not for agents');
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/docs.git'), '');
    assert.equal(fill(access.env, 'https://git.example.com:8443/acme/other.git'), 'tok-one', 'the rest of the host: the first owner’s login');
    assert.match(access.context, /^- git\.example\.com:8443\/acme\/web — as `two` \(Two\)$/m);
    assert.match(access.context, /^- git\.example\.com:8443\/acme\/docs — no login for agents/m);
    assert.deepEqual(
      Object.keys(access.env).filter((k) => k.startsWith('HUB_GIT_')).sort(),
      ['HUB_GIT_PASS_0', 'HUB_GIT_PASS_1', 'HUB_GIT_USER_0', 'HUB_GIT_USER_1'],
    );
    assert.ok(!JSON.stringify(Object.entries(access.env).filter(([k]) => k.startsWith('GIT_CONFIG_'))).includes('tok-'), 'the secrets are only in their own variables');
    // the same keys, in the same order, as git_auth.rs gives (hosts, their ports, then the repositories)
    assert.deepEqual(
      Object.entries(access.env).filter(([k]) => k.startsWith('GIT_CONFIG_KEY_')).map(([, v]) => v.replace(/^credential\.https:\/\/git\.example\.com|\.helper$/g, '')),
      ['', '', ':8443', ':8443', ':8443/acme/web', ':8443/acme/web', ':8443/acme/web.git', ':8443/acme/web.git', ':8443/acme/docs', ':8443/acme/docs.git'],
    );
  } finally {
    groups.delete(g.id);
    for (const p of [api, web, docs]) projects.delete(p.id);
    for (const l of listGitLogins()) deleteGitLogin(l.id);
  }
});
