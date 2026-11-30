/**
 * The hub's own tools for agents (`hub_*` in the hub MCP): read what the hub has — projects,
 * groups, SSH connections, git logins, secrets' names, run commands — and change it on the
 * person's word. The MCP process (mcp/hub-mcp.ts, `hubness mcp`) only forwards: the list
 * (`GET /sessions/:id/hub/tools`) and the calls (`POST /sessions/:id/hub`) are the server's,
 * the same in the Rust server (`hub_tools.rs`).
 *
 * Every change asks in the session's feed (an approval card with `hub`), whatever the agent's
 * permission mode: a repository or a previewed page could tell the agent to do things. "For
 * this session" on the card allows that kind of change without asking until the hub restarts.
 * A change waits for its answer outside the HTTP call: the call returns `{ pending }` and the
 * MCP process polls `GET /sessions/:id/hub/:requestId`. No tool returns a secret's value or a
 * private key.
 */
import { randomUUID } from 'node:crypto';
import type { GitLoginInfo, HubActionField, HubActionInfo, HubToolResult, McpCatalogVar, McpInstallOption, Project, ProjectGroup, ProjectMcpServer, SshConnection } from '@hubness/shared';
import { groups, projects, sessions } from './db/index.ts';
import { groupProjects, listProjects, updateGroup, updateProject } from './catalog.ts';
import { runtimeOf } from './environments.ts';
import { HttpError } from './errors.ts';
import { gitLoginsOf, listGitLogins } from './git-auth.ts';
import { remoteHosts } from './git.ts';
import { createRun, listRuns } from './runs.ts';
import { isActive, sessionFeed } from './runtime.ts';
import { listSecrets } from './secrets.ts';
import { createSsh, listSsh, setSshBindings, sshBindings, testSsh } from './ssh.ts';
import { catalogLookup, mcpCatalog } from './mcp-catalog.ts';
import { ADMIN_TOOLS, adminDispatch } from './hub-tools-admin.ts';
import { bindMcpServer, createMcpServer, deleteMcpServer, findMcpServer, listMcpServers, mcpBindings, unbindMcpServer, updateMcpServer } from './project-mcp.ts';

type Args = Record<string, unknown>;

import { HUB_TOOLS as BASE_TOOLS } from './hub-tools-spec.ts';
/** Every hub tool, as `tools/list` gives them. */
export const hubTools = () => [...BASE_TOOLS, ...ADMIN_TOOLS];

// ---------- finding things by name or id ----------

const s = (v: unknown) => (typeof v === 'string' ? v.trim() : '');

function pick<T extends { id: string; name: string }>(list: T[], ref: string, what: string): T {
  const exact = list.find((x) => x.id === ref) ?? list.find((x) => x.name === ref);
  if (exact) return exact;
  const loose = list.filter((x) => x.name.toLowerCase() === ref.toLowerCase());
  if (loose.length === 1) return loose[0]!;
  const names = list.map((x) => x.name).join(', ') || 'none';
  throw new HttpError(404, loose.length ? `Several ${what}s are called ${ref}: use the id` : `No ${what} ${ref}. There are: ${names}`);
}

/** The project or group a tool works on: the one named, else the session's. */
function owner(sessionId: string, a: Args): { project: Project } | { group: ProjectGroup } {
  if (s(a.project)) return { project: pick(listProjects(), s(a.project), 'project') };
  if (s(a.group)) return { group: pick(groups.list(), s(a.group), 'group') };
  const sess = sessions.get(sessionId);
  const p = sess?.projectId ? projects.get(sess.projectId) : undefined;
  if (p) return { project: p };
  const g = sess?.groupId ? groups.get(sess.groupId) : undefined;
  if (g) return { group: g };
  throw new HttpError(400, 'This chat belongs to no project: say which project (or group)');
}

function projectOf(sessionId: string, a: Args): Project {
  const o = owner(sessionId, { project: a.project });
  if (!('project' in o)) throw new HttpError(400, 'Say which project');
  return o.project;
}

const connection = (ref: unknown): SshConnection => pick(listSsh(), s(ref), 'SSH connection');
const sshOwner = (o: { project: Project } | { group: ProjectGroup }) => ('project' in o ? { project: o.project.id } : { group: o.group.id });
const ownerName = (o: { project: Project } | { group: ProjectGroup }) => ('project' in o ? `project ${o.project.name}` : `group ${o.group.name}`);
const oneLine = (t: string) => t.replace(/\s*\n\s*/g, ' ').trim();

// ---------- reading ----------

const loginLabel = (l: GitLoginInfo) => l.name || l.account || l.username;
const describeSsh = (c: SshConnection) => `\`${c.name}\` — ${c.username}@${c.host}:${c.port}${c.description ? ` — ${oneLine(c.description)}` : ''}${c.hostKeys.trim() ? '' : ' (not tested yet: agents get it after hub_ssh_test)'}`;

async function context(sessionId: string, a: Args): Promise<string> {
  let o: { project: Project } | { group: ProjectGroup };
  try {
    o = owner(sessionId, a);
  } catch (e) {
    if (s(a.project) || s(a.group)) throw e;
    return `This chat belongs to no project. The hub has ${listProjects().length} projects and ${groups.list().length} groups (hub_projects lists them); name one to see its servers and logins.`;
  }
  const out: string[] = [];
  const logins = listGitLogins();
  let hosts: string[] = [];
  if ('project' in o) {
    const p = o.project;
    out.push(`# Project ${p.name}`, `id ${p.id} · folder ${p.path}${p.repoUrl ? ` · remote ${p.repoUrl}` : ''}`);
    const inGroups = groups.list().filter((g) => g.projectIds.includes(p.id));
    if (inGroups.length) out.push(`groups: ${inGroups.map((g) => g.name).join(', ')}`);
    if (p.description) out.push(`description: ${oneLine(p.description)}`);
    hosts = await remoteHosts(p.path).catch(() => []);
  } else {
    const g = o.group;
    out.push(`# Group ${g.name}`, `id ${g.id} · projects: ${groupProjects(g).map((p) => p.name).join(', ') || 'none'}`);
    if (g.description) out.push(`description: ${oneLine(g.description)}`);
  }
  const bound = sshBindings(sshOwner(o));
  out.push('', '## SSH connections');
  if (bound.length) for (const b of bound) out.push(`- ${describeSsh(b.connection)}${b.note ? ` — here: ${oneLine(b.note)}` : ''}`);
  else out.push('- none attached');
  const free = listSsh().filter((c) => !bound.some((b) => b.connection.id === c.id));
  if (free.length) out.push(`Not attached here (hub_ssh_bind): ${free.map((c) => c.name).join(', ')}`);

  const mcp = mcpBindings(sshOwner(o));
  out.push('', '## MCP servers');
  if (mcp.length) for (const b of mcp) out.push(`- \`${b.server.name}\`${b.server.description ? ` — ${oneLine(b.server.description)}` : ''}${b.note ? ` — here: ${oneLine(b.note)}` : ''}`);
  else out.push('- none attached');
  const freeMcp = listMcpServers().filter((x) => !mcp.some((b) => b.server.id === x.id));
  if (freeMcp.length) out.push(`Not attached here (hub_mcp_bind): ${freeMcp.map((x) => x.name).join(', ')}`);

  const of = gitLoginsOf('project' in o ? { project: o.project.id } : { group: o.group.id }, hosts);
  out.push('', '## Git logins (HTTPS)');
  if (of.effective.length)
    for (const c of of.effective) {
      const l = c.loginId ? logins.find((x) => x.id === c.loginId) : undefined;
      const from = { project: 'its own', group: "the group's", default: "the host's default", none: '' }[c.source];
      out.push(l ? `- ${c.host} — ${loginLabel(l)} (${l.account || l.username}), ${from}${c.agents ? '; agents may push with it' : ''}` : `- ${c.host} — no login`);
    }
  else out.push('- no remotes or logins');

  if ('project' in o) {
    const p = o.project;
    const sec = listSecrets(p.id);
    out.push('', '## Secrets');
    out.push(sec.length ? `${sec.map((x) => x.name).join(', ')} — ${runtimeOf(p).shareSecretsWithAgents ? 'in the environment of agent sessions here' : 'not shared with agents'} (values are never shown)` : '- none');
    const runs = listRuns(p);
    out.push('', '## Run commands');
    out.push(...(runs.length ? runs.map((r) => `- ${r.name}: \`${r.command}\`${r.port ? ` (port ${r.port})` : ''}${r.primary ? ' — primary' : ''}`) : ['- none']));
  }
  return out.join('\n');
}

function projectsText(): string {
  const out = ['# Projects'];
  for (const p of listProjects()) out.push(`- ${p.name} — id ${p.id} — ${p.path}${p.repoUrl ? ` — ${p.repoUrl}` : ''}`);
  const gs = groups.list();
  if (gs.length) {
    out.push('', '# Groups');
    for (const g of gs) out.push(`- ${g.name} — id ${g.id} — ${groupProjects(g).map((p) => p.name).join(', ') || 'no projects'}`);
  }
  return out.join('\n');
}

function sshText(): string {
  const list = listSsh();
  return list.length ? ['# SSH connections', ...list.map((c) => `- ${describeSsh(c)}`)].join('\n') : 'The hub holds no SSH connections yet (hub_ssh_create adds one).';
}

// ---------- MCP servers ----------

const mcpServer = (ref: unknown): ProjectMcpServer => {
  const x = findMcpServer(s(ref));
  if (!x) throw new HttpError(404, `No MCP server ${s(ref)}. There are: ${listMcpServers().map((m) => m.name).join(', ') || 'none'}`);
  return x;
};

const strings = (v: unknown): Record<string, string> =>
  v && typeof v === 'object' && !Array.isArray(v) ? Object.fromEntries(Object.entries(v as Args).filter(([, x]) => typeof x === 'string') as [string, string][]) : {};

const howRun = (x: { transport: string; command?: string | null; args?: string[]; url?: string | null }) =>
  x.transport === 'stdio' ? `stdio: ${[x.command, ...(x.args ?? [])].filter(Boolean).join(' ')}` : `${x.transport}: ${x.url}`;

function catalogText(entries: { id: string; title: string; description: string; options: McpInstallOption[] }[]): string {
  if (!entries.length) return 'Nothing found in the catalog.';
  const out: string[] = [];
  for (const e of entries) {
    out.push(`- ${e.title} — id ${e.id} — ${oneLine(e.description)}`);
    e.options.forEach((o, i) => {
      const vars = [...o.env, ...o.headers].map((v) => `${v.name}${v.required ? '' : '?'}${v.secret ? ' (secret)' : ''}`);
      out.push(`  option ${i}: ${howRun(o)}${vars.length ? ` — needs ${vars.join(', ')}` : ''}`);
    });
  }
  return out.join('\n');
}

/** A catalog var as a card field (its value given in the chat: not a field). */
const field = (v: McpCatalogVar, kind: 'env' | 'header'): HubActionField => ({ name: v.name, description: v.description, secret: v.secret, required: v.required, kind, ...(v.value && !v.secret ? { value: v.value } : {}) });

/** Lines for values given in the chat: a secret masked. */
const givenLines = (vals: Record<string, string>, secret: (name: string) => boolean) =>
  Object.entries(vals).map(([k, v]) => `${k}: ${secret(k) ? '•••• (given in the chat)' : v}`);

/** The card's values for its fields, split into variables and headers; a required one left empty fails the change. */
function filled(fields: HubActionField[], values: Record<string, string>): { env: Record<string, string>; headers: Record<string, string> } {
  const env: Record<string, string> = {};
  const headers: Record<string, string> = {};
  for (const f of fields) {
    const v = (values[f.name] ?? '').trim();
    if (!v) {
      if (f.required) throw new HttpError(400, `${f.name} is required`);
      continue;
    }
    (f.kind === 'header' ? headers : env)[f.name] = v;
  }
  return { env, headers };
}

// ---------- changes, on the person's word ----------

interface Pending {
  sessionId: string;
  action: string;
  run: (values: Record<string, string>) => Promise<string> | string;
  /** waiting — for the person; running — allowed, the change is being made; done — `result` holds the outcome. */
  state: 'waiting' | 'running' | 'done';
  result?: HubToolResult;
  /** Asked during a turn: when that turn is gone before the answer, the change expires. */
  inTurn: boolean;
}

const pending = new Map<string, Pending>();
/** Kinds of change allowed "for this session", per session (until the hub restarts). */
const remembered = new Map<string, Set<string>>();

async function perform(p: Pending, values: Record<string, string> = {}): Promise<HubToolResult> {
  try {
    return { text: await p.run(values) };
  } catch (e) {
    return { text: (e as Error).message, isError: true };
  }
}

/** Ask the person (or not, when this kind is remembered); the change runs once allowed. */
async function ask(sessionId: string, info: HubActionInfo, run: (values: Record<string, string>) => Promise<string> | string): Promise<HubToolResult> {
  const id = `hub:${randomUUID()}`;
  const feed = sessionFeed(sessionId);
  const p: Pending = { sessionId, action: info.action, run, state: 'waiting', inTurn: isActive(sessionId) };
  // a card with values to fill in always asks: nothing is remembered for them
  if (!info.fields?.length && remembered.get(sessionId)?.has(info.action)) {
    feed.put(`ap:${id}`, { kind: 'approval', requestId: id, toolName: `hub_${info.action}`, input: {}, status: 'allowed', hub: { ...info, remembered: true } });
    return perform(p);
  }
  pending.set(id, p);
  feed.put(`ap:${id}`, { kind: 'approval', requestId: id, toolName: `hub_${info.action}`, input: {}, status: 'pending', hub: info });
  feed.setStatus('waiting');
  return { pending: id };
}

/** The person's answer to a hub change (`POST /sessions/:id/approvals/hub:…`); false — nothing waits under that id. */
export async function respondHub(
  sessionId: string,
  requestId: string,
  d: { decision: 'allow' | 'deny'; reason?: string; remember?: boolean; values?: Record<string, string> },
): Promise<boolean> {
  const p = pending.get(requestId);
  if (!p || p.sessionId !== sessionId || p.state !== 'waiting') return false;
  const feed = sessionFeed(sessionId);
  if (d.decision === 'allow') {
    if (d.remember) {
      const set = remembered.get(sessionId) ?? new Set<string>();
      set.add(p.action);
      remembered.set(sessionId, set);
    }
    p.state = 'running';
    feed.patch(`ap:${requestId}`, { status: 'allowed' });
    p.result = await perform(p, d.values ?? {});
    p.state = 'done';
  } else {
    const reason = d.reason?.trim();
    p.result = { text: `The person declined this change${reason ? `: ${reason}` : ''}.`, isError: true };
    p.state = 'done';
    feed.patch(`ap:${requestId}`, { status: 'denied', ...(reason ? { reason } : {}) });
  }
  feed.setStatus('running');
  return true;
}

/** `GET /sessions/:id/hub/:requestId`: the change's outcome, or still waiting (asked in a turn that is gone: it expires). */
export function pollHub(sessionId: string, requestId: string): HubToolResult {
  const p = pending.get(requestId);
  if (!p || p.sessionId !== sessionId) throw new HttpError(404, 'No such hub request');
  if (p.state === 'done' && p.result) {
    pending.delete(requestId);
    return p.result;
  }
  if (p.state === 'waiting' && p.inTurn && !isActive(sessionId)) {
    pending.delete(requestId);
    sessionFeed(sessionId).patch(`ap:${requestId}`, { status: 'expired' });
    return { text: 'The session stopped before the person answered.', isError: true };
  }
  return { pending: requestId };
}

/** Forget a session's "for this session" choices and its waiting changes (the session is deleted). */
export function forgetHubSession(sessionId: string) {
  remembered.delete(sessionId);
  for (const [id, p] of pending) if (p.sessionId === sessionId) pending.delete(id);
}

// ---------- the call ----------

export async function callHubTool(sessionId: string, tool: string, a: Args = {}): Promise<HubToolResult> {
  if (!sessions.get(sessionId)) throw new HttpError(404, 'Session not found');
  try {
    return await dispatch(sessionId, tool, a);
  } catch (e) {
    if (e instanceof HttpError) return { text: e.message, isError: true };
    throw e;
  }
}

async function dispatch(sessionId: string, tool: string, a: Args): Promise<HubToolResult> {
  switch (tool) {
    case 'hub_context':
      return { text: await context(sessionId, a) };
    case 'hub_projects':
      return { text: projectsText() };
    case 'hub_ssh_connections':
      return { text: sshText() };
    case 'hub_ssh_bind': {
      const o = owner(sessionId, a);
      const c = connection(a.connection);
      const note = s(a.note);
      const lines = [`${c.username}@${c.host}:${c.port}${c.description ? ` — ${oneLine(c.description)}` : ''}`];
      if (note) lines.push(`Note: ${note}`);
      if (!c.hostKeys.trim()) lines.push('Not tested yet: agents get it after a test.');
      return ask(sessionId, { action: 'ssh.bind', title: `Attach SSH ${c.name} to ${ownerName(o)}`, lines }, () => {
        const keep = sshBindings(sshOwner(o)).filter((b) => b.connection.id !== c.id).map((b) => ({ connectionId: b.connection.id, note: b.note }));
        setSshBindings(sshOwner(o), { bindings: [...keep, { connectionId: c.id, note }] });
        return `Attached ${c.name} to ${ownerName(o)}.${c.hostKeys.trim() ? ' Agent sessions there reach it as `ssh ' + c.name + '` from their next message.' : ' It is not tested yet: hub_ssh_test, then agents get it.'}`;
      });
    }
    case 'hub_ssh_unbind': {
      const o = owner(sessionId, a);
      const c = connection(a.connection);
      const now = sshBindings(sshOwner(o));
      if (!now.some((b) => b.connection.id === c.id)) return { text: `${c.name} is not attached to ${ownerName(o)}.` };
      return ask(sessionId, { action: 'ssh.unbind', title: `Detach SSH ${c.name} from ${ownerName(o)}`, lines: [] }, () => {
        setSshBindings(sshOwner(o), { bindings: sshBindings(sshOwner(o)).filter((b) => b.connection.id !== c.id).map((b) => ({ connectionId: b.connection.id, note: b.note })) });
        return `Detached ${c.name} from ${ownerName(o)}.`;
      });
    }
    case 'hub_ssh_create': {
      const port = typeof a.port === 'number' ? a.port : null;
      const body = { name: s(a.name), host: s(a.host), port, username: s(a.username), description: s(a.description) };
      const lines = [`${body.username}@${body.host}:${port ?? 22}`, ...(body.description ? [body.description] : []), 'The hub generates a new key for it.'];
      return ask(sessionId, { action: 'ssh.create', title: `Add SSH connection ${body.name}`, lines }, () => {
        const c = createSsh(body);
        const line = `mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo '${c.publicKey.trim()}' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys`;
        return `Added ${c.name}. Its public key:\n${c.publicKey.trim()}\n\nOn the server, as ${c.username}, the person runs:\n${line}\n\nThen hub_ssh_test ${c.name}.`;
      });
    }
    case 'hub_ssh_test': {
      const c = connection(a.connection);
      return ask(sessionId, { action: 'ssh.test', title: `Connect to ${c.name} and trust its host key`, lines: [`${c.username}@${c.host}:${c.port}`] }, async () => {
        const r = await testSsh(c.id);
        if (!r.ok) throw new Error(`Can't connect to ${c.name}: ${r.output}`);
        return `Connected to ${c.name}; its host key is trusted now. Agents of the projects it is attached to get it from their next message.`;
      });
    }
    case 'hub_project_update': {
      const p = projectOf(sessionId, a);
      const patch: { name?: string; description?: string; instructions?: string } = {};
      for (const k of ['name', 'description', 'instructions'] as const) if (typeof a[k] === 'string') patch[k] = a[k] as string;
      if (!Object.keys(patch).length) return { text: 'Nothing to change: give name, description or instructions.', isError: true };
      const lines = Object.entries(patch).map(([k, v]) => `${k}: ${oneLine(v).slice(0, 300) || '(empty)'}`);
      return ask(sessionId, { action: 'project.update', title: `Change project ${p.name}`, lines }, () => {
        const now = projects.get(p.id) ?? p;
        const r = updateProject(p.id, { name: now.name, description: now.description, instructions: now.instructions, ...patch });
        return `Project ${r.name} changed (${Object.keys(patch).join(', ')}).`;
      });
    }
    case 'hub_group_update': {
      const g = pick(groups.list(), s(a.group), 'group');
      const patch: { name?: string; description?: string; instructions?: string } = {};
      for (const k of ['name', 'description', 'instructions'] as const) if (typeof a[k] === 'string') patch[k] = a[k] as string;
      if (!Object.keys(patch).length) return { text: 'Nothing to change: give name, description or instructions.', isError: true };
      const lines = Object.entries(patch).map(([k, v]) => `${k}: ${oneLine(v).slice(0, 300) || '(empty)'}`);
      return ask(sessionId, { action: 'group.update', title: `Change group ${g.name}`, lines }, () => {
        const now = groups.get(g.id) ?? g;
        const r = updateGroup(g.id, { name: now.name, description: now.description, instructions: now.instructions, ...patch });
        return `Group ${r.name} changed (${Object.keys(patch).join(', ')}).`;
      });
    }
    case 'hub_run_add': {
      const p = projectOf(sessionId, a);
      const body = { name: s(a.name), command: s(a.command), port: typeof a.port === 'number' ? a.port : null };
      const lines = [`${body.name}: ${body.command}${body.port ? ` (port ${body.port})` : ''}`];
      return ask(sessionId, { action: 'run.add', title: `Add a run command to ${p.name}`, lines }, () => {
        const r = createRun(projects.get(p.id) ?? p, body);
        return `Added the run command ${r.name} to ${p.name}.`;
      });
    }
    case 'hub_mcp_catalog': {
      const r = await mcpCatalog(s(a.query) || undefined, undefined);
      return { text: catalogText(r.entries) };
    }
    case 'hub_mcp_servers': {
      const list = listMcpServers();
      if (!list.length) return { text: 'The hub keeps no MCP servers for projects yet (hub_mcp_add adds one).' };
      const names = (ids: string[], all: { id: string; name: string }[]) => ids.map((id) => all.find((x) => x.id === id)?.name ?? id);
      return {
        text: [
          '# MCP servers for projects',
          ...list.map((x) => {
            const where = [...names(x.projectIds, listProjects()).map((n) => `project ${n}`), ...names(x.groupIds, groups.list()).map((n) => `group ${n}`)];
            return `- \`${x.name}\` — ${howRun(x)}${x.description ? ` — ${oneLine(x.description)}` : ''}${x.env.length ? ` — variables: ${x.env.join(', ')}` : ''} — attached to: ${where.join(', ') || 'nothing'}`;
          }),
        ].join('\n'),
      };
    }
    case 'hub_mcp_add': {
      const target = s(a.project) || s(a.group) || sessions.get(sessionId)?.projectId || sessions.get(sessionId)?.groupId ? owner(sessionId, a) : null;
      const givenEnv = strings(a.env);
      const givenHeaders = strings(a.headers);
      let def: { transport: 'stdio' | 'http' | 'sse'; command: string; args: string[]; url: string; name: string; description: string; catalog: string };
      const fields: HubActionField[] = [];
      let secretVar = (_: string) => true;
      if (s(a.catalog)) {
        const id = s(a.catalog);
        const found = await catalogLookup(id);
        if (!found) return { text: `No catalog entry ${id}: look it up with hub_mcp_catalog.`, isError: true };
        const o = found.options[typeof a.option === 'number' ? a.option : 0];
        if (!found.options.length) return { text: `${found.title} has no way to run it the hub knows: add it by hand (command or url).`, isError: true };
        if (!o) return { text: `${found.title} has no option ${String(a.option)}: options 0…${found.options.length - 1}.`, isError: true };
        for (const v of o.env) if (!(v.name in givenEnv)) fields.push(field(v, 'env'));
        for (const v of o.headers) if (!(v.name in givenHeaders)) fields.push(field(v, 'header'));
        const vars = [...o.env, ...o.headers];
        secretVar = (n) => vars.find((v) => v.name === n)?.secret ?? true;
        def = { transport: o.transport, command: o.command ?? '', args: o.args, url: o.url ?? '', name: s(a.name) || found.suggestedName, description: s(a.description) || found.description, catalog: found.id };
      } else {
        const transport = (s(a.transport) || (s(a.url) ? 'http' : 'stdio')) as 'stdio' | 'http' | 'sse';
        def = { transport, command: s(a.command), args: Array.isArray(a.args) ? a.args.filter((x): x is string => typeof x === 'string') : [], url: s(a.url), name: s(a.name), description: s(a.description), catalog: '' };
        for (const n of Array.isArray(a.ask) ? a.ask.filter((x): x is string => typeof x === 'string') : []) fields.push({ name: n, description: '', secret: true, required: true, kind: 'env' });
      }
      if (!def.name) return { text: 'Give it a name.', isError: true };
      if (findMcpServer(def.name)) return { text: `The hub already keeps an MCP server named ${def.name}: hub_mcp_bind attaches it.`, isError: true };
      const note = s(a.note);
      const lines = [howRun(def), ...(def.description ? [def.description] : []), ...givenLines({ ...givenEnv, ...givenHeaders }, secretVar)];
      if (target) lines.push(`Attach to ${ownerName(target)}${note ? ` — ${note}` : ''}`);
      return ask(sessionId, { action: 'mcp.add', title: `Add MCP server ${def.name}`, lines, ...(fields.length ? { fields } : {}) }, (values) => {
        const v = filled(fields, values);
        const x = createMcpServer({ ...def, env: { ...givenEnv, ...v.env }, headers: { ...givenHeaders, ...v.headers } });
        if (target) bindMcpServer(sshOwner(target), x.id, note);
        return `Added the MCP server ${x.name}${target ? ` and attached it to ${ownerName(target)}: agent sessions there get its tools (mcp__${x.name}__…) from their next message` : ' (attached to nothing yet: hub_mcp_bind)'}.`;
      });
    }
    case 'hub_mcp_bind': {
      const o = owner(sessionId, a);
      const x = mcpServer(a.server);
      const note = s(a.note);
      return ask(sessionId, { action: 'mcp.bind', title: `Attach MCP server ${x.name} to ${ownerName(o)}`, lines: [howRun(x), ...(x.description ? [x.description] : []), ...(note ? [`Note: ${note}`] : [])] }, () => {
        bindMcpServer(sshOwner(o), x.id, note);
        return `Attached ${x.name} to ${ownerName(o)}: agent sessions there get its tools from their next message.`;
      });
    }
    case 'hub_mcp_unbind': {
      const o = owner(sessionId, a);
      const x = mcpServer(a.server);
      if (!mcpBindings(sshOwner(o)).some((b) => b.server.id === x.id)) return { text: `${x.name} is not attached to ${ownerName(o)}.` };
      return ask(sessionId, { action: 'mcp.unbind', title: `Detach MCP server ${x.name} from ${ownerName(o)}`, lines: [] }, () => {
        unbindMcpServer(sshOwner(o), x.id);
        return `Detached ${x.name} from ${ownerName(o)}.`;
      });
    }
    case 'hub_mcp_set': {
      const x = mcpServer(a.server);
      const givenEnv = strings(a.env);
      const fields: HubActionField[] = (Array.isArray(a.ask) ? a.ask.filter((n): n is string => typeof n === 'string') : [])
        .filter((n) => !(n in givenEnv))
        .map((n) => ({ name: n, description: x.env.includes(n) ? 'A new value' : '', secret: true, required: true, kind: 'env' as const }));
      const description = typeof a.description === 'string' ? a.description : undefined;
      if (!fields.length && !Object.keys(givenEnv).length && description === undefined) return { text: 'Nothing to change: give ask, env or description.', isError: true };
      const lines = [...givenLines(givenEnv, () => true), ...(description !== undefined ? [`description: ${oneLine(description) || '(empty)'}`] : [])];
      return ask(sessionId, { action: 'mcp.set', title: `Change MCP server ${x.name}`, lines, ...(fields.length ? { fields } : {}) }, (values) => {
        const v = filled(fields, values);
        updateMcpServer(x.id, { env: { ...givenEnv, ...v.env }, ...(description !== undefined ? { description } : {}) });
        return `Changed ${x.name}: agent sessions get the new values from their next message.`;
      });
    }
    case 'hub_mcp_remove': {
      const x = mcpServer(a.server);
      const where = x.projectIds.length + x.groupIds.length;
      return ask(sessionId, { action: 'mcp.remove', title: `Remove MCP server ${x.name} from the hub`, lines: where ? [`Attached to ${where} project(s) / group(s): they lose it.`] : [] }, () => {
        deleteMcpServer(x.id);
        return `Removed ${x.name}.`;
      });
    }
    default: {
      const r = await adminDispatch(tool, a, (info, run) => ask(sessionId, info, run));
      return r ?? { text: `Unknown hub tool ${tool}`, isError: true };
    }
  }
}
