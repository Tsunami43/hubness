import { makeRepo, tmp } from './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import * as git from '../src/git.ts';
import { agentGitAccess, authProblem, createGitLogin, deleteGitLogin, gitAuthFor, listGitLogins, normalizeHost, resolveLogin, setGitLoginBindings, updateGitLogin } from '../src/git-auth.ts';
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
  assert.deepEqual([l.host, l.username, l.kind, l.isDefault], ['gitlab.example.com', 'alice', 'password', true]);
  assert.ok(!JSON.stringify(listGitLogins()).includes('pa$$word'));
  assert.ok(!gitLoginRows.list()[0]!.secret.includes('pa$$word'), 'secret is encrypted in the DB');

  assert.deepEqual(gitAuthFor(['git@gitlab.example.com:group/repo.git']), { args: [], env: {} }, 'ssh remotes are not touched');
  assert.deepEqual(gitAuthFor(['https://github.com/a/b.git']), { args: [], env: {} }, 'no login for another host');
  const auth = gitAuthFor(['https://gitlab.example.com/group/repo.git']);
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

test('git auth: the login of a project — its own, then its group’s, then the host’s default', () => {
  const home = createGitLogin({ host: 'github.com', name: 'Home', username: 'me', kind: 'token', secret: 'ghp_home' });
  const work = createGitLogin({ host: 'github.com', name: 'Work', username: 'me-acme', kind: 'token', secret: 'ghp_work' });
  const lab = createGitLogin({ host: 'gitlab.com', username: 'me', kind: 'token', secret: 'glpat' });
  assert.deepEqual([home.isDefault, work.isDefault], [true, false], 'the first login of a host is its default');
  const p = projects.create('resolve', join(tmp, 'resolve-repo'), 'normal');
  const g = groups.create({ name: 'Acme', projectIds: [p.id] });
  try {
    assert.equal(resolveLogin({ project: p.id }, 'github.com').login?.id, home.id);
    assert.equal(resolveLogin({ project: p.id }, 'github.com').source, 'default');
    assert.equal(resolveLogin({ project: p.id }, 'example.org').source, 'none');

    setGitLoginBindings({ group: g.id }, [{ loginId: work.id, agents: true }]);
    assert.deepEqual(
      (({ login, ...r }) => ({ ...r, id: login?.id }))(resolveLogin({ project: p.id }, 'github.com')),
      { agents: true, source: 'group', groupId: g.id, id: work.id },
    );
    assert.equal(JSON.parse(gitAuthFor(['https://github.com/acme/x.git'], { project: p.id }).env.HUB_GIT_CREDENTIALS!)['github.com'].password, 'ghp_work');
    assert.equal(JSON.parse(gitAuthFor(['https://github.com/me/x.git']).env.HUB_GIT_CREDENTIALS!)['github.com'].password, 'ghp_home', 'no project: the default');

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

    // the default moves; deleting it hands it to the next login of the host
    assert.equal(updateGitLogin(work.id, { isDefault: true }).isDefault, true);
    assert.equal(listGitLogins().find((l) => l.id === home.id)?.isDefault, false);
    assert.throws(() => updateGitLogin(work.id, { isDefault: false }), /default/);
    deleteGitLogin(work.id);
    assert.equal(listGitLogins().find((l) => l.id === home.id)?.isDefault, true);
    assert.equal(resolveLogin({ project: p.id }, 'github.com').login?.id, home.id);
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

    const none = await git.ops.push(dir);
    assert.equal(none.ok, false);
    assert.deepEqual(none.auth, { host: '127.0.0.1', protocol: 'https', reason: 'missing' });

    const login = createGitLogin({ host: '127.0.0.1', username: 'alice', kind: 'password', secret: 'wrong' });
    const wrong = await git.ops.push(dir);
    assert.equal(wrong.ok, false);
    assert.equal(wrong.auth?.reason, 'rejected');

    updateGitLogin(login.id, { kind: 'token', secret: 's3cret' });
    const pushed = await git.ops.push(dir);
    assert.equal(pushed.ok, true, pushed.output);
    assert.equal(sh(dir, 'rev-parse', '@{u}'), sh(dir, 'rev-parse', 'HEAD'));
    assert.equal((await git.ops.fetch(dir)).ok, true);
    assert.ok(!readFileSync(join(dir, '.git/config'), 'utf8').includes('credential'), 'nothing written to the repo config');
  } finally {
    for (const l of listGitLogins()) deleteGitLogin(l.id);
    server.close();
  }
});
