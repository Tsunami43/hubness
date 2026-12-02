import './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { MIGRATIONS, migrate, newerDatabase, schemaVersion, type Migration } from '../src/db/migrations.ts';

const latest = Math.max(...MIGRATIONS.map((m) => m.version));

test('a fresh database is migrated to the latest version, and a second run does nothing', () => {
  const db = new DatabaseSync(':memory:');
  assert.equal(migrate(db).length, MIGRATIONS.length);
  assert.equal(schemaVersion(db), latest);
  assert.deepEqual(migrate(db), []);
  const tables = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all().map((r) => r.name);
  for (const t of ['projects', 'sessions', 'events', 'project_groups', 'group_members', 'kv']) assert.ok(tables.includes(t), t);
});

test('a database from before versioning (user_version 0, old columns) is upgraded in place', () => {
  const db = new DatabaseSync(':memory:');
  // an early schema: projects without the later columns, one row in it
  db.exec(`CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
           CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL);
           INSERT INTO kv VALUES ('migration.explicitProjects', 'true', '2026-01-01');
           INSERT INTO projects VALUES ('p1', 'kept', '/repos/kept', '2026-01-01', '2026-01-01');`);
  migrate(db);
  const cols = db.prepare('PRAGMA table_info(projects)').all().map((r) => r.name);
  for (const c of ['kind', 'description', 'instructions', 'runtime', 'language']) assert.ok(cols.includes(c), c);
  assert.equal(db.prepare("SELECT kind FROM projects WHERE id = 'p1'").get()?.kind, 'normal');
  assert.equal(schemaVersion(db), latest);
});

test('a failing migration rolls back and leaves the previous version', () => {
  const db = new DatabaseSync(':memory:');
  migrate(db);
  const broken: Migration = {
    version: latest + 1,
    name: 'broken',
    up(d) {
      d.exec('CREATE TABLE half_done (x INTEGER)');
      throw new Error('boom');
    },
  };
  assert.throws(() => migrate(db, [...MIGRATIONS, broken]), /Migration .* \(broken\) failed: boom/);
  assert.equal(schemaVersion(db), latest);
  assert.equal(db.prepare("SELECT name FROM sqlite_master WHERE name = 'half_done'").get(), undefined);
});

test('the Rust server has the same migrations: versions and names, in order', () => {
  // both servers open one SQLite file: a migration added to only one of them breaks the other
  const rs = readFileSync(join(import.meta.dirname, '../../../crates/server/src/db/migrations.rs'), 'utf8');
  const list = rs.slice(rs.indexOf('pub const MIGRATIONS'), rs.indexOf('];', rs.indexOf('pub const MIGRATIONS')));
  const rust = [...list.matchAll(/Migration \{ version: (\d+), name: "((?:[^"\\]|\\.)*)"/g)].map((m) => ({ version: Number(m[1]), name: m[2] }));
  assert.ok(rust.length > 0, 'the Rust list was found');
  assert.deepEqual(rust, MIGRATIONS.map((m) => ({ version: m.version, name: m.name })));
  // and the refusal of a newer database says the same thing
  assert.ok(rs.includes(newerDatabase(0, 0).replace(/version 0/, 'version {at}').replace(/\(0\)/, '({known})')), 'the same message in both servers');
});

test('a database from a newer hubness is refused, not half-used', () => {
  const db = new DatabaseSync(':memory:');
  migrate(db);
  db.exec('PRAGMA user_version = 99');
  assert.throws(() => migrate(db), { message: newerDatabase(99, latest) });
  assert.equal(schemaVersion(db), 99, 'left as it is');
});

test('v9 → v11: the single login of each host (v8) becomes a login of its own; no login is a default', () => {
  const db = new DatabaseSync(':memory:');
  db.exec('PRAGMA foreign_keys = ON');
  migrate(db, MIGRATIONS.filter((m) => m.version <= 8));
  const add = db.prepare('INSERT INTO git_credentials (host, username, kind, secret, updated_at, check_status, checked_at, check_error, account, avatar, avatar_type) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)');
  add.run('github.com', 'me', 'token', 'v1:aaa', '2026-01-01T00:00:00.000Z', 'ok', '2026-01-02T00:00:00.000Z', '', 'octocat', new Uint8Array([1, 2, 3]), 'image/png');
  add.run('git.example.com', 'alice', 'password', 'v1:bbb', '2026-02-01T00:00:00.000Z', '', null, '', '', null, '');
  migrate(db, MIGRATIONS.filter((m) => m.version <= 10));
  assert.deepEqual(db.prepare('SELECT is_default FROM git_logins ORDER BY host').all().map((r) => r.is_default), [1, 1], 'v9 marked them as defaults');
  assert.deepEqual(migrate(db).map((m) => m.version), MIGRATIONS.filter((m) => m.version > 10).map((m) => m.version));

  const rows = db.prepare('SELECT * FROM git_logins ORDER BY host').all();
  assert.deepEqual(
    rows.map((r) => [r.host, r.username, r.kind, r.secret, r.name, r.author_name, r.author_email, r.check_status, r.checked_at, r.account, r.avatar_type, r.created_at, r.updated_at]),
    [
      ['git.example.com', 'alice', 'password', 'v1:bbb', '', '', '', '', null, '', '', '2026-02-01T00:00:00.000Z', '2026-02-01T00:00:00.000Z'],
      ['github.com', 'me', 'token', 'v1:aaa', '', '', '', 'ok', '2026-01-02T00:00:00.000Z', 'octocat', 'image/png', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'],
    ],
  );
  assert.deepEqual([...(rows[1]!.avatar as Uint8Array)], [1, 2, 3]);
  assert.ok(rows.every((r) => /^[0-9a-f]{32}$/.test(r.id as string)) && rows[0]!.id !== rows[1]!.id, 'each login got its own id');
  assert.throws(() => db.prepare('SELECT 1 FROM git_credentials').get(), /no such table/);
  assert.equal(db.prepare('SELECT COUNT(*) AS n FROM git_login_bindings').get()?.n, 0);
  // v11: the default mark is gone (the logins stay, nothing is bound for the projects that relied on it)
  assert.ok(!db.prepare('PRAGMA table_info(git_logins)').all().some((c) => c.name === 'is_default'));
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM sqlite_master WHERE name = 'git_logins_default'").get()?.n, 0);
  db.prepare("INSERT INTO git_logins (id, host, username, kind, secret, created_at, updated_at) VALUES ('x', 'github.com', 'b', 'token', 's', 't', 't')").run();
  // a binding goes with its login
  db.exec("INSERT INTO projects (id, name, path, created_at, updated_at) VALUES ('p1', 'p', '/r/p', 't', 't')");
  db.prepare("INSERT INTO git_login_bindings (login_id, host, project_id, agents) VALUES (?, 'github.com', 'p1', 1)").run(rows[1]!.id as string);
  db.prepare('DELETE FROM git_logins WHERE id = ?').run(rows[1]!.id as string);
  assert.equal(db.prepare('SELECT COUNT(*) AS n FROM git_login_bindings').get()?.n, 0);
});

test('the Rust server’s v9, v10 and v11 are the same SQL, statement for statement', () => {
  const rs = readFileSync(join(import.meta.dirname, '../../../crates/server/src/db/migrations.rs'), 'utf8');
  const ts = readFileSync(join(import.meta.dirname, '../src/db/migrations.ts'), 'utf8');
  const sql = (text: string, from: string, to: string) =>
    text
      .slice(text.indexOf(from), text.indexOf(to))
      .split('\n')
      .map((l) => l.trim())
      // `)` alone closes a Rust call, `);` a statement
      .filter((l) => l !== ')' && /^(CREATE|ALTER|INSERT|SELECT|FROM|DROP|\)|[a-z_]+ (TEXT|INTEGER|BLOB))/.test(l))
      .map((l) => l.replace(/[`",]+;?$/, ''));
  const tsSql = sql(ts, 'export function gitLogins(', 'export const MIGRATIONS');
  assert.ok(tsSql.length > 40, 'the statements were found');
  assert.deepEqual(sql(rs, 'fn git_logins(', 'pub fn schema_version'), tsSql);
});
