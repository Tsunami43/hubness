import { db, now } from './connection.ts';

// ---------- secrets (values are already encrypted — see secrets.ts) ----------

export const secretRows = {
  list(projectId: string): { name: string; value: string; updatedAt: string }[] {
    return db
      .prepare('SELECT name, value, updated_at FROM secrets WHERE project_id = ? ORDER BY name')
      .all(projectId)
      .map((r) => ({ name: r.name as string, value: r.value as string, updatedAt: r.updated_at as string }));
  },
  set(projectId: string, name: string, value: string) {
    db.prepare(
      `INSERT INTO secrets (project_id, name, value, updated_at) VALUES (?, ?, ?, ?)
       ON CONFLICT(project_id, name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at`,
    ).run(projectId, name, value, now());
  },
  delete(projectId: string, name: string) {
    db.prepare('DELETE FROM secrets WHERE project_id = ? AND name = ?').run(projectId, name);
  },
};

// ---------- git logins (secret is already encrypted — see git-auth.ts) ----------

export interface GitLoginRow {
  id: string;
  host: string;
  name: string;
  username: string;
  kind: string;
  secret: string;
  isDefault: boolean;
  authorName: string;
  authorEmail: string;
  createdAt: string;
  updatedAt: string;
  /** '' — never checked; 'ok' | 'failed' | 'unknown'. */
  checkStatus: string;
  checkedAt: string | null;
  checkError: string;
  account: string;
  hasAvatar: boolean;
}

export interface GitCheckResult {
  status: 'ok' | 'failed' | 'unknown';
  error: string;
  account: string;
  /** undefined — keep the picture there is; null — there is none. */
  avatar?: { type: string; data: Uint8Array } | null;
  /** The account's own name and e-mail: the commit author when the login has none yet. */
  author?: { name: string; email: string };
}

const LOGIN_COLS =
  'id, host, name, username, kind, secret, is_default, author_name, author_email, created_at, updated_at, check_status, checked_at, check_error, account, avatar IS NOT NULL AS has_avatar';

const toLogin = (r: Record<string, unknown>): GitLoginRow => ({
  id: r.id as string,
  host: r.host as string,
  name: r.name as string,
  username: r.username as string,
  kind: r.kind as string,
  secret: r.secret as string,
  isDefault: Boolean(r.is_default),
  authorName: r.author_name as string,
  authorEmail: r.author_email as string,
  createdAt: r.created_at as string,
  updatedAt: r.updated_at as string,
  checkStatus: r.check_status as string,
  checkedAt: (r.checked_at as string | null) ?? null,
  checkError: r.check_error as string,
  account: r.account as string,
  hasAvatar: Boolean(r.has_avatar),
});

/**
 * `kv` key of a login whose author the person emptied: a check no longer fills it from the
 * account (the same key in git_auth.rs).
 */
const authorClearedKey = (id: string) => `git-login.author-cleared.${id}`;

export const gitLoginRows = {
  /** By host, the default first, then in the order they were added. */
  list(): GitLoginRow[] {
    return db.prepare(`SELECT ${LOGIN_COLS} FROM git_logins ORDER BY host, is_default DESC, created_at, id`).all().map(toLogin);
  },
  get(id: string): GitLoginRow | null {
    const r = db.prepare(`SELECT ${LOGIN_COLS} FROM git_logins WHERE id = ?`).get(id);
    return r ? toLogin(r) : null;
  },
  defaultOf(host: string): GitLoginRow | null {
    const r = db.prepare(`SELECT ${LOGIN_COLS} FROM git_logins WHERE host = ? AND is_default = 1`).get(host);
    return r ? toLogin(r) : null;
  },
  insert(r: { id: string; host: string; name: string; username: string; kind: string; secret: string; authorName: string; authorEmail: string }) {
    const t = now();
    db.prepare(
      'INSERT INTO git_logins (id, host, name, username, kind, secret, author_name, author_email, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
    ).run(r.id, r.host, r.name, r.username, r.kind, r.secret, r.authorName, r.authorEmail, t, t);
  },
  /** Name and author only: what the last check said still holds. */
  describe(id: string, name: string, authorName: string, authorEmail: string) {
    db.prepare('UPDATE git_logins SET name = ?, author_name = ?, author_email = ? WHERE id = ?').run(name, authorName, authorEmail, id);
  },
  /** The person emptied the author (or gave one again): an emptied author stays empty. */
  setAuthorCleared(id: string, cleared: boolean) {
    if (cleared) db.prepare("INSERT INTO kv (key, value, updated_at) VALUES (?, 'true', ?) ON CONFLICT(key) DO NOTHING").run(authorClearedKey(id), now());
    else db.prepare('DELETE FROM kv WHERE key = ?').run(authorClearedKey(id));
  },
  /** A new login is a new question: what the last check said no longer holds. */
  setLogin(id: string, username: string, kind: string, secret: string) {
    db.prepare(
      "UPDATE git_logins SET username = ?, kind = ?, secret = ?, updated_at = ?, check_status = '', checked_at = NULL, check_error = '', account = '', avatar = NULL, avatar_type = '' WHERE id = ?",
    ).run(username, kind, secret, now(), id);
  },
  /** Make it the host's default (the previous one stops being it). */
  makeDefault(id: string, host: string) {
    db.prepare('UPDATE git_logins SET is_default = 0 WHERE host = ? AND id != ?').run(host, id);
    db.prepare('UPDATE git_logins SET is_default = 1 WHERE id = ?').run(id);
  },
  /** A host with logins always has a default: the oldest one when none is. */
  ensureDefault(host: string) {
    if (gitLoginRows.defaultOf(host)) return;
    const r = db.prepare('SELECT id FROM git_logins WHERE host = ? ORDER BY created_at, id LIMIT 1').get(host) as { id: string } | undefined;
    if (r) db.prepare('UPDATE git_logins SET is_default = 1 WHERE id = ?').run(r.id);
  },
  delete(id: string) {
    db.prepare('DELETE FROM git_logins WHERE id = ?').run(id);
    db.prepare('DELETE FROM kv WHERE key = ?').run(authorClearedKey(id));
  },
  checked(id: string, r: GitCheckResult) {
    // who it is stays known when the host refuses or can't be asked: it is still that account
    db.prepare("UPDATE git_logins SET check_status = ?, checked_at = ?, check_error = ?, account = CASE WHEN ? != '' THEN ? ELSE account END WHERE id = ?").run(
      r.status,
      now(),
      r.error,
      r.account,
      r.account,
      id,
    );
    if (r.avatar !== undefined) db.prepare('UPDATE git_logins SET avatar = ?, avatar_type = ? WHERE id = ?').run(r.avatar?.data ?? null, r.avatar?.type ?? '', id);
    // the author is the person's to set: only an empty one is filled, and not one they emptied
    if (r.author && (r.author.name || r.author.email))
      db.prepare(
        "UPDATE git_logins SET author_name = ?, author_email = ? WHERE id = ? AND author_name = '' AND author_email = '' AND NOT EXISTS (SELECT 1 FROM kv WHERE key = ?)",
      ).run(r.author.name, r.author.email, id, authorClearedKey(id));
  },
  avatar(id: string): { type: string; data: Uint8Array } | null {
    const r = db.prepare('SELECT avatar, avatar_type FROM git_logins WHERE id = ?').get(id) as { avatar: Uint8Array | null; avatar_type: string } | undefined;
    return r?.avatar ? { type: r.avatar_type, data: r.avatar } : null;
  },
};

export interface GitBindingRow {
  loginId: string;
  host: string;
  projectId: string | null;
  groupId: string | null;
  agents: boolean;
}

export type GitOwner = { project: string } | { group: string };
const ownerCol = (o: GitOwner): [string, string] => ('project' in o ? ['project_id', o.project] : ['group_id', o.group]);
const toBinding = (r: Record<string, unknown>): GitBindingRow => ({
  loginId: r.login_id as string,
  host: r.host as string,
  projectId: (r.project_id as string | null) ?? null,
  groupId: (r.group_id as string | null) ?? null,
  agents: Boolean(r.agents),
});

export const gitBindingRows = {
  of(o: GitOwner): GitBindingRow[] {
    const [col, id] = ownerCol(o);
    return db.prepare(`SELECT login_id, host, project_id, group_id, agents FROM git_login_bindings WHERE ${col} = ? ORDER BY host`).all(id).map(toBinding);
  },
  /** The bindings of the groups a project is in (by group name), for one host. */
  ofProjectGroups(projectId: string): GitBindingRow[] {
    return db
      .prepare(
        `SELECT b.login_id, b.host, b.project_id, b.group_id, b.agents FROM git_login_bindings b
         JOIN group_members m ON m.group_id = b.group_id JOIN project_groups g ON g.id = b.group_id
         WHERE m.project_id = ? ORDER BY g.name COLLATE NOCASE, g.id`,
      )
      .all(projectId)
      .map(toBinding);
  },
  replace(o: GitOwner, list: { host: string; loginId: string; agents: boolean }[]) {
    const [col, id] = ownerCol(o);
    db.prepare(`DELETE FROM git_login_bindings WHERE ${col} = ?`).run(id);
    for (const b of list) db.prepare(`INSERT INTO git_login_bindings (login_id, host, ${col}, agents) VALUES (?, ?, ?, ?)`).run(b.loginId, b.host, id, b.agents ? 1 : 0);
  },
  set(o: GitOwner, host: string, loginId: string, agents: boolean) {
    const [col, id] = ownerCol(o);
    db.prepare(`DELETE FROM git_login_bindings WHERE ${col} = ? AND host = ?`).run(id, host);
    db.prepare(`INSERT INTO git_login_bindings (login_id, host, ${col}, agents) VALUES (?, ?, ?, ?)`).run(loginId, host, id, agents ? 1 : 0);
  },
};
