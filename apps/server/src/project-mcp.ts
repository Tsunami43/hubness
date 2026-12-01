/**
 * MCP servers the hub keeps for projects and groups (Harness → MCP → For projects): Grafana for
 * one project, a database for another. The definition is the hub's, with the values of its
 * variables and headers encrypted (secrets.ts: the server id and the name are the context);
 * servers are attached to projects and groups with a note on what each is for there, like SSH
 * connections. For each turn the hub hands the attached servers to the agent (RunContext
 * `mcpServers`) and tells it what they are (turnMcp) — nothing is written to the agents' own
 * configs, which stay what Harness → MCP manages. The Rust server does the same in
 * `project_mcp.rs`.
 */
import { randomUUID } from 'node:crypto';
import type { McpTransport, ProjectMcpBinding, ProjectMcpServer, ProjectMcpServerInput } from '@hubness/shared';
import { db, now, tx } from './db/connection.ts';
import { HttpError } from './errors.ts';
import { decrypt, encrypt } from './secrets.ts';
import type { McpServerSpec } from './agents/types.ts';

type Owner = { project: string } | { group: string };

// AAD namespace: a value moved to another server or variable won't decrypt
const NS = 'mcp-server';
const NAME_RE = /^[A-Za-z0-9_-]{1,64}$/;
const VAR_RE = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
const HEADER_RE = /^[A-Za-z0-9-]{1,128}$/;
const TRANSPORTS: McpTransport[] = ['stdio', 'http', 'sse'];
/** Names taken: the hub's own MCP server. */
const RESERVED = new Set(['hub']);

interface Row {
  id: string;
  name: string;
  transport: string;
  command: string;
  args: string;
  url: string;
  env: string;
  headers: string;
  description: string;
  catalog: string;
  created_at: string;
  updated_at: string;
}

const parse = <T>(text: string, fallback: T): T => {
  try {
    return JSON.parse(text) as T;
  } catch {
    return fallback;
  }
};

function toServer(r: Row): ProjectMcpServer {
  const bound = db.prepare('SELECT project_id, group_id FROM mcp_bindings WHERE server_id = ?').all(r.id) as { project_id: string | null; group_id: string | null }[];
  return {
    id: r.id,
    name: r.name,
    transport: r.transport as McpTransport,
    command: r.command,
    args: parse<string[]>(r.args, []),
    url: r.url,
    env: Object.keys(parse<Record<string, string>>(r.env, {})).sort(),
    headers: Object.keys(parse<Record<string, string>>(r.headers, {})).sort(),
    description: r.description,
    catalog: r.catalog,
    projectIds: bound.flatMap((b) => (b.project_id ? [b.project_id] : [])),
    groupIds: bound.flatMap((b) => (b.group_id ? [b.group_id] : [])),
    createdAt: r.created_at,
    updatedAt: r.updated_at,
  };
}

const row = (id: string) => db.prepare('SELECT * FROM mcp_servers WHERE id = ?').get(id) as Row | undefined;

export function listMcpServers(): ProjectMcpServer[] {
  return (db.prepare('SELECT * FROM mcp_servers ORDER BY name COLLATE NOCASE').all() as unknown as Row[]).map(toServer);
}

export function mcpServerOr404(id: string): ProjectMcpServer {
  const r = row(id);
  if (!r) throw new HttpError(404, 'MCP server not found');
  return toServer(r);
}

/** By id, else by name (case-insensitive). */
export function findMcpServer(ref: string): ProjectMcpServer | null {
  const r = row(ref) ?? (db.prepare('SELECT * FROM mcp_servers WHERE name = ? COLLATE NOCASE').get(ref) as Row | undefined);
  return r ? toServer(r) : null;
}

// ---------- validation ----------

const line = (v: string) => !/[\r\n\0]/.test(v);

function checkName(v: unknown): string {
  const n = typeof v === 'string' ? v.trim() : '';
  if (!NAME_RE.test(n)) throw new HttpError(400, 'Name: 1–64 letters, digits, - or _');
  if (RESERVED.has(n.toLowerCase())) throw new HttpError(400, `Name: ${n} is the hub's own server`);
  return n;
}

function checkDefinition(transport: McpTransport, command: string, url: string) {
  if (transport === 'stdio' && !command) throw new HttpError(400, 'Command is required for a stdio server');
  if (transport !== 'stdio' && !/^https?:\/\/\S+$/i.test(url)) throw new HttpError(400, 'URL: an http:// or https:// address');
}

/** Values merged into the stored (encrypted) map: a string sets, null removes, absent keeps. */
function mergeValues(id: string, kind: 'env' | 'header', stored: Record<string, string>, given: unknown): Record<string, string> {
  if (given === undefined) return stored;
  if (!given || typeof given !== 'object' || Array.isArray(given)) throw new HttpError(400, `${kind === 'env' ? 'env' : 'headers'}: an object of names and values`);
  // no prototype: a variable named __proto__ is a key like any other
  const out: Record<string, string> = Object.assign(Object.create(null), stored);
  for (const [name, value] of Object.entries(given as Record<string, unknown>)) {
    if (!(kind === 'env' ? VAR_RE : HEADER_RE).test(name)) throw new HttpError(400, `${kind === 'env' ? 'Variable' : 'Header'} name ${name} is not valid`);
    if (value === null) {
      delete out[name];
      continue;
    }
    if (typeof value !== 'string' || value.length > 8192 || !line(value)) throw new HttpError(400, `${name}: one line of at most 8192 characters`);
    out[name] = encrypt(NS, `${id}/${kind}/${name}`, value);
  }
  return out;
}

/** A text field, trimmed. A NUL can't be passed to a process (argv, the system prompt): refused here. */
function text(v: unknown, field: string, max: number): string {
  const s = typeof v === 'string' ? v.trim() : '';
  if (s.length > max) throw new HttpError(400, `${field}: at most ${max} characters`);
  if (s.includes('\0')) throw new HttpError(400, `${field}: a NUL character is not allowed`);
  return s;
}

function args(v: unknown): string[] {
  if (v === undefined) return [];
  if (!Array.isArray(v) || v.some((a) => typeof a !== 'string' || a.length > 4096 || a.includes('\0')) || v.length > 100) throw new HttpError(400, 'args: a list of strings');
  return v as string[];
}

// ---------- changes ----------

export function createMcpServer(b: ProjectMcpServerInput): ProjectMcpServer {
  const name = checkName(b.name);
  const transport = (b.transport ?? 'stdio') as McpTransport;
  if (!TRANSPORTS.includes(transport)) throw new HttpError(400, 'transport: stdio, http or sse');
  const command = text(b.command, 'command', 1000);
  const url = text(b.url, 'url', 2000);
  checkDefinition(transport, command, url);
  if (findMcpServer(name)) throw new HttpError(409, `An MCP server named ${name} exists`);
  const id = randomUUID();
  const env = mergeValues(id, 'env', {}, b.env);
  const headers = mergeValues(id, 'header', {}, b.headers);
  const t = now();
  db.prepare(
    'INSERT INTO mcp_servers (id, name, transport, command, args, url, env, headers, description, catalog, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
  ).run(id, name, transport, transport === 'stdio' ? command : '', JSON.stringify(transport === 'stdio' ? args(b.args) : []), transport === 'stdio' ? '' : url, JSON.stringify(env), JSON.stringify(headers), text(b.description, 'description', 4000), text(b.catalog, 'catalog', 300), t, t);
  return mcpServerOr404(id);
}

export function updateMcpServer(id: string, b: ProjectMcpServerInput): ProjectMcpServer {
  const r = row(id);
  if (!r) throw new HttpError(404, 'MCP server not found');
  const name = b.name === undefined ? r.name : checkName(b.name);
  if (name.toLowerCase() !== r.name.toLowerCase() && findMcpServer(name)) throw new HttpError(409, `An MCP server named ${name} exists`);
  const transport = (b.transport ?? r.transport) as McpTransport;
  if (!TRANSPORTS.includes(transport)) throw new HttpError(400, 'transport: stdio, http or sse');
  const command = b.command === undefined ? r.command : text(b.command, 'command', 1000);
  const url = b.url === undefined ? r.url : text(b.url, 'url', 2000);
  checkDefinition(transport, command, url);
  const env = mergeValues(id, 'env', parse(r.env, {}), b.env);
  const headers = mergeValues(id, 'header', parse(r.headers, {}), b.headers);
  db.prepare('UPDATE mcp_servers SET name = ?, transport = ?, command = ?, args = ?, url = ?, env = ?, headers = ?, description = ?, catalog = ?, updated_at = ? WHERE id = ?').run(
    name,
    transport,
    transport === 'stdio' ? command : '',
    transport === 'stdio' ? JSON.stringify(b.args === undefined ? parse(r.args, []) : args(b.args)) : '[]',
    transport === 'stdio' ? '' : url,
    JSON.stringify(env),
    JSON.stringify(headers),
    b.description === undefined ? r.description : text(b.description, 'description', 4000),
    b.catalog === undefined ? r.catalog : text(b.catalog, 'catalog', 300),
    now(),
    id,
  );
  return mcpServerOr404(id);
}

export function deleteMcpServer(id: string) {
  if (!row(id)) throw new HttpError(404, 'MCP server not found');
  db.prepare('DELETE FROM mcp_servers WHERE id = ?').run(id);
}

// ---------- bindings ----------

const column = (o: Owner): [string, string] => ('project' in o ? ['project_id', o.project] : ['group_id', o.group]);

export function mcpBindings(o: Owner): ProjectMcpBinding[] {
  const [col, id] = column(o);
  const rows = db.prepare(`SELECT server_id, note FROM mcp_bindings WHERE ${col} = ? ORDER BY position, rowid`).all(id) as { server_id: string; note: string }[];
  return rows.flatMap((b) => {
    const r = row(b.server_id);
    return r ? [{ server: toServer(r), note: b.note }] : [];
  });
}

/** Replace the owner's servers (in the order given; a repeated one is ignored). */
export function setMcpBindings(o: Owner, list: { serverId: string; note?: string }[]): ProjectMcpBinding[] {
  const [col, id] = column(o);
  tx(() => {
    db.prepare(`DELETE FROM mcp_bindings WHERE ${col} = ?`).run(id);
    const seen = new Set<string>();
    list.forEach((b, i) => {
      if (seen.has(b.serverId)) return;
      seen.add(b.serverId);
      if (!row(b.serverId)) throw new HttpError(400, `No MCP server ${b.serverId}`);
      db.prepare(`INSERT INTO mcp_bindings (server_id, ${col}, note, position) VALUES (?, ?, ?, ?)`).run(b.serverId, id, text(b.note, 'note', 2000), i);
    });
  });
  return mcpBindings(o);
}

/** Attach one server (its note replaced when it is attached already). */
export function bindMcpServer(o: Owner, serverId: string, note: string) {
  const keep = mcpBindings(o).filter((b) => b.server.id !== serverId).map((b) => ({ serverId: b.server.id, note: b.note }));
  setMcpBindings(o, [...keep, { serverId, note }]);
}

export function unbindMcpServer(o: Owner, serverId: string) {
  setMcpBindings(o, mcpBindings(o).filter((b) => b.server.id !== serverId).map((b) => ({ serverId: b.server.id, note: b.note })));
}

// ---------- a turn ----------

/** The servers of the owners, each once, in order (the first owner's note wins). */
function boundTo(owners: Owner[]): ProjectMcpBinding[] {
  const out: ProjectMcpBinding[] = [];
  for (const o of owners) for (const b of mcpBindings(o)) if (!out.some((x) => x.server.id === b.server.id)) out.push(b);
  return out;
}

function decrypted(id: string, kind: 'env' | 'header', stored: Record<string, string>): Record<string, string> | null {
  const out: Record<string, string> = Object.create(null);
  for (const [name, blob] of Object.entries(stored)) {
    try {
      out[name] = decrypt(NS, `${id}/${kind}/${name}`, blob);
    } catch {
      return null;
    }
  }
  return out;
}

/** The agent's context about the servers (the same text as `turn_context` in project_mcp.rs). */
export function mcpContext(list: ProjectMcpBinding[]): string {
  if (!list.length) return '';
  let out =
    '## MCP servers\nThe hub gives this session these MCP servers (their tools are named mcp__<name>__…). Read what each one reaches before using it; be careful with production.';
  for (const { server: s, note } of list) {
    out += `\n- \`${s.name}\``;
    if (s.description) out += ` — ${s.description.replace(/\s*\n\s*/g, ' ')}`;
    if (note) out += ` In this project: ${note.replace(/\s*\n\s*/g, ' ')}`;
  }
  return out;
}

/**
 * The attached servers of a turn: the specs for the agent, the context, and the servers that
 * could not be handed over (a value the secret key no longer opens).
 */
export function turnMcp(owners: Owner[]): { servers: McpServerSpec[]; context: string; failed: string[] } {
  const servers: McpServerSpec[] = [];
  const given: ProjectMcpBinding[] = [];
  const failed: string[] = [];
  for (const b of boundTo(owners)) {
    const r = row(b.server.id);
    if (!r) continue;
    const env = decrypted(r.id, 'env', parse(r.env, {}));
    const headers = decrypted(r.id, 'header', parse(r.headers, {}));
    if (!env || !headers) {
      failed.push(r.name);
      continue;
    }
    servers.push(
      r.transport === 'stdio'
        ? { name: r.name, transport: 'stdio', command: r.command, args: parse<string[]>(r.args, []), env }
        : { name: r.name, transport: r.transport as 'http' | 'sse', command: '', args: [], env: {}, url: r.url, headers },
    );
    given.push(b);
  }
  return { servers, context: mcpContext(given), failed };
}
