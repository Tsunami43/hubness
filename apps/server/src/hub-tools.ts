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
import type { GitLoginInfo, HubActionInfo, HubToolResult, Project, ProjectGroup, SshConnection } from '@hubness/shared';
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

type Args = Record<string, unknown>;

export { HUB_TOOLS } from './hub-tools-spec.ts';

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

// ---------- changes, on the person's word ----------

interface Pending {
  sessionId: string;
  action: string;
  run: () => Promise<string> | string;
  /** waiting — for the person; running — allowed, the change is being made; done — `result` holds the outcome. */
  state: 'waiting' | 'running' | 'done';
  result?: HubToolResult;
  /** Asked during a turn: when that turn is gone before the answer, the change expires. */
  inTurn: boolean;
}

const pending = new Map<string, Pending>();
/** Kinds of change allowed "for this session", per session (until the hub restarts). */
const remembered = new Map<string, Set<string>>();

async function perform(p: Pending): Promise<HubToolResult> {
  try {
    return { text: await p.run() };
  } catch (e) {
    return { text: (e as Error).message, isError: true };
  }
}

/** Ask the person (or not, when this kind is remembered); the change runs once allowed. */
async function ask(sessionId: string, info: HubActionInfo, run: () => Promise<string> | string): Promise<HubToolResult> {
  const id = `hub:${randomUUID()}`;
  const feed = sessionFeed(sessionId);
  const p: Pending = { sessionId, action: info.action, run, state: 'waiting', inTurn: isActive(sessionId) };
  if (remembered.get(sessionId)?.has(info.action)) {
    feed.put(`ap:${id}`, { kind: 'approval', requestId: id, toolName: `hub_${info.action}`, input: {}, status: 'allowed', hub: { ...info, remembered: true } });
    return perform(p);
  }
  pending.set(id, p);
  feed.put(`ap:${id}`, { kind: 'approval', requestId: id, toolName: `hub_${info.action}`, input: {}, status: 'pending', hub: info });
  feed.setStatus('waiting');
  return { pending: id };
}

/** The person's answer to a hub change (`POST /sessions/:id/approvals/hub:…`); false — nothing waits under that id. */
export async function respondHub(sessionId: string, requestId: string, d: { decision: 'allow' | 'deny'; reason?: string; remember?: boolean }): Promise<boolean> {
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
    p.result = await perform(p);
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
    default:
      return { text: `Unknown hub tool ${tool}`, isError: true };
  }
}
