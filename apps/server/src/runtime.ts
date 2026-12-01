import { appendFileSync, createWriteStream, mkdirSync, rmSync, type WriteStream } from 'node:fs';
import { join } from 'node:path';
import type { ApprovalDecision, Attachment, HubEvent, Project, ProjectGroup, Session, SessionStatus } from '@hubness/shared';
import { bus } from './bus.ts';
import { HttpError } from './errors.ts';
import { config } from './config.ts';
import { cards, events, groups, projects, sessions } from './db/index.ts';
import { groupAgentContext, groupProjects, sessionInstructions } from './catalog.ts';
import { projectContext, sessionSystemPrompt } from './context.ts';
import { attachmentsNote } from './attachments.ts';
import { groupWorkspace } from './workspaces/index.ts';
import { findAgent } from './agents/registry.ts';
import type { EventBody, McpServerSpec, RunContext, RunHandle } from './agents/types.ts';
import { fileURLToPath } from 'node:url';
import { agentWrap, runtimeOf } from './environments.ts';
import { secretEnv } from './secrets.ts';
import { sessionSetup, untestedSsh, type Owner, type SessionSsh } from './ssh.ts';
import { agentGitAccess } from './git-auth.ts';
import { turnMcp } from './project-mcp.ts';
import { syncAuthorSync } from './git.ts';

/**
 * A running agent process. `answered`: the agent has finished its turn (a `result`) but the
 * process lingers — Claude Code waits for its background tasks before it exits. The session
 * is idle for the user then; the agent may still come back on its own (a background task
 * finished), which makes it running again. `retired`: replaced by a newer turn or stopped
 * after its answer — whatever it still says is dropped.
 */
interface ActiveTurn {
  handle: RunHandle;
  answered: boolean;
  retired: boolean;
  /** The turn's feed: events the hub itself adds while the turn runs (hub changes asked for) go through it. */
  feed?: Pick<RunContext, 'put' | 'patch' | 'get' | 'setStatus'>;
}

const active = new Map<string, ActiveTurn>();

/** Event kinds that mean the agent is at work again (new events, not updates of old ones). */
const WORK_KINDS = new Set<HubEvent['kind']>(['text', 'thinking', 'tool', 'approval']);

/** Default titles — replaced by the first message (Russian ones are for old records). */
const DEFAULT_TITLES = new Set(['New session', 'New chat', 'Новая сессия', 'Новый чат']);

export { HttpError };

/** The agent is at work in the session (a process that only lingers after its answer is not). */
export function isActive(sessionId: string) {
  const t = active.get(sessionId);
  return Boolean(t && !t.answered);
}

const turnEndListeners = new Set<(sessionId: string) => void>();

/** Call `fn` when a session's turn is over (answered, its process gone, or retired): what waited for that turn expires. */
export function onTurnEnd(fn: (sessionId: string) => void) {
  turnEndListeners.add(fn);
}

function turnEnded(sessionId: string) {
  for (const fn of turnEndListeners) fn(sessionId);
}

/**
 * Stop the session's process quietly: nothing it says reaches the feed. For one lingering after
 * its answer, and for a session being deleted (its events would have no session to belong to).
 */
export function retire(sessionId: string) {
  const t = active.get(sessionId);
  if (!t) return;
  t.retired = true;
  active.delete(sessionId);
  t.handle.stop();
  turnEnded(sessionId);
}

function emitSession(s: Session) {
  bus.emitSession(s.id, { type: 'session', session: s });
  bus.emitGlobal({ type: 'session', session: s });
}

export function setSessionStatus(id: string, status: SessionStatus) {
  const s = sessions.update(id, { status });
  if (s) emitSession(s);
}

export function sessionCwd(s: Session): string {
  if (s.projectId) {
    const p = projects.get(s.projectId);
    if (!p) throw new HttpError(404, 'Session project not found');
    return p.path;
  }
  if (s.groupId) {
    const g = groups.get(s.groupId);
    if (!g) throw new HttpError(404, 'Session group not found');
    return groupWorkspace(g.id, groupProjects(g)).path;
  }
  if (s.cwd) {
    mkdirSync(s.cwd, { recursive: true });
    return s.cwd;
  }
  // old chats from before Inbox
  const dir = join(config.chatsDir, s.id);
  mkdirSync(dir, { recursive: true });
  return dir;
}

const MCP_SCRIPT = fileURLToPath(new URL('./mcp/hub-mcp.ts', import.meta.url));

function hubMcp(sessionId: string): McpServerSpec {
  return {
    name: 'hub',
    command: process.execPath,
    args: ['--disable-warning=ExperimentalWarning', MCP_SCRIPT],
    env: { HUB_URL: config.selfUrl, HUB_SESSION_ID: sessionId },
  };
}

/** Start a turn: record the user message, launch the agent, return the updated session. */
export function sendMessage(sessionId: string, text: string, attachments: Attachment[] = []): Session {
  let session = acceptMessage(sessionId, text, attachments);
  session = titled(session, text, attachments);
  if (session.projectId) projects.touch(session.projectId);
  if (session.groupId) groups.touch(session.groupId);

  const cwd = sessionCwd(session);
  const scope = turnScope(session, cwd);
  // after a chat is moved into a project, the agent gets a conversation summary (once)
  const handoff = sessions.getHandoff(sessionId);
  if (handoff) sessions.setHandoff(sessionId, null);
  const log = openTurnLog(sessionId);
  // this turn's place among the running ones (the handle comes once the agent starts)
  const turn: ActiveTurn = { handle: null as unknown as RunHandle, answered: false, retired: false };
  const feed = turnFeed(sessionId, turn);
  turn.feed = feed;
  const ssh = turnSsh(scope.owners, sessionId);
  // the logins of the project's bindings marked for agents; the bound author signs the agent's commits
  const gitAccess = agentGitAccess(scope.owners);
  // the MCP servers the hub keeps for the project / group, for this turn
  const mcp = turnMcp(scope.owners);
  for (const p of scope.project ? [scope.project] : scope.members) syncAuthorSync(p.path, p.id);
  const context = [scope.context, ssh.session?.context, mcp.context, gitAccess.context].filter(Boolean).join('\n\n') || null;
  const ctx: RunContext = {
    session,
    cwd,
    // the agent is told where attached files are; images also go to the model directly (adapters)
    prompt: (handoff ? `${handoff}\n${text}` : text) + attachmentsNote(attachments),
    attachments,
    // a group session sees exactly the member repositories (real paths, not symlinks)
    extraDirs: scope.group ? scope.members.map((p) => p.path) : [],
    systemPrompt: sessionSystemPrompt(sessionInstructions(), context),
    mcpServers: [hubMcp(sessionId), ...mcp.servers],
    env: { ...(scope.project && runtimeOf(scope.project).shareSecretsWithAgents ? secretEnv(scope.project.id) : {}), ...(ssh.session?.env ?? {}), ...gitAccess.env },
    wrap: sshWrap(scope.wrap, ssh.session),
    ...feed,
    setAgentSessionId(id) {
      if (turn.retired || session.agentSessionId === id) return;
      session = sessions.update(sessionId, { agentSessionId: id })!;
    },
    history: () => events.list(sessionId),
    // a retired process (replaced, or its session deleted) writes nothing anymore
    raw: (line) => {
      if (!turn.retired) log.raw(line);
    },
  };

  feed.put(`u:${Date.now()}`, { kind: 'user', text, ...(attachments.length ? { attachments } : {}) });
  log.raw(JSON.stringify({ hub: 'user', ts: new Date().toISOString(), text, attachments: attachments.map((a) => a.path) }));
  for (const [tag, level, notice] of ssh.notices) feed.put(`${tag}:${Date.now()}`, { kind: 'notice', level, text: notice });
  if (mcp.failed.length)
    feed.put(`mcp:${Date.now()}`, { kind: 'notice', level: 'error', text: `MCP: ${mcp.failed.join(', ')} can't be opened (the secret key changed) — enter its values again in Harness → MCP.` });
  setSessionStatus(sessionId, 'running');

  return launch(sessionId, session.agent.kind, ctx, turn, () => {
    // the session was deleted while its agent ran: what the stream still held must not bring the log back
    log.close(() => {
      if (!sessions.get(sessionId)) removeSessionLog(sessionId);
    });
    // the process is gone: its ssh-agent and config go away
    ssh.session?.dispose();
  });
}

/** The session exists, is not busy and the message is not empty; a lingering previous turn is retired. */
function acceptMessage(sessionId: string, text: string, attachments: Attachment[]): Session {
  const session = sessions.get(sessionId);
  if (!session) throw new HttpError(404, 'Session not found');
  if (isActive(sessionId)) throw new HttpError(409, 'The agent is still working — wait for it or stop it');
  if (!text.trim() && !attachments.length) throw new HttpError(400, 'Empty message');
  // the previous turn's process still waits for its background tasks: the new turn replaces it
  retire(sessionId);
  return session;
}

/** A session with a default title is named after its first message. */
function titled(session: Session, text: string, attachments: Attachment[]): Session {
  if (session.title && !DEFAULT_TITLES.has(session.title)) return session;
  const t = (text.trim() || attachments.map((a) => a.name).join(', ')).replace(/\s+/g, ' ');
  return sessions.update(session.id, { title: t.length > 60 ? t.slice(0, 57) + '…' : t })!;
}

/** What the session belongs to: its project or group, and what follows from it for the agent. */
interface TurnScope {
  project: Project | undefined;
  group: ProjectGroup | undefined;
  /** The group's repositories (empty for a project or a chat). */
  members: Project[];
  /** Whose SSH connections the turn gets (a group: its own and its repositories'). */
  owners: Owner[];
  /** The project manifest / group context for the system prompt. */
  context: string | null;
  /** The sandbox launcher, if the scope runs sandboxed. */
  wrap: RunContext['wrap'];
}

function turnScope(session: Session, cwd: string): TurnScope {
  const project = session.projectId ? projects.get(session.projectId) : undefined;
  const group = session.groupId ? groups.get(session.groupId) : undefined;
  const members = group ? groupProjects(group) : [];
  if (project)
    return { project, group, members, owners: [{ project: project.id }], context: projectContext(project), wrap: agentWrap({ kind: 'project', project }) };
  if (group)
    return {
      project,
      group,
      members,
      owners: [{ group: group.id }, ...members.map((p) => ({ project: p.id }))],
      context: groupAgentContext(group),
      wrap: agentWrap({ kind: 'group', group, projects: members, cwd }),
    };
  return { project, group, members, owners: [], context: null, wrap: agentWrap(null) };
}

/** The turn's SSH: its session (ssh-agent, config, wrappers) and the notices for the feed. */
interface TurnSsh {
  session: SessionSsh | null;
  /** [uid prefix, level, text] of each notice. */
  notices: [string, 'error' | 'info', string][];
}

/** Set up the SSH connections of the owners for one turn. A broken setup (an unreadable key,
 * no runtime folder) costs the turn its SSH, not the turn. */
function turnSsh(owners: Owner[], sessionId: string): TurnSsh {
  let session: SessionSsh | null = null;
  let problem: string | null = null;
  let untested: string[] = [];
  try {
    untested = untestedSsh(owners);
    session = sessionSetup(owners, sessionId);
    if (session?.failed.length) problem = `SSH: the key of ${session.failed.join(', ')} could not be loaded — not available in this turn.`;
  } catch (e) {
    problem = `SSH connections are not available in this turn: ${(e as Error).message}`;
  }
  const notices: TurnSsh['notices'] = [];
  if (problem) notices.push(['ssh', 'error', problem]);
  if (untested.length) {
    const many = untested.length > 1;
    notices.push([
      'ssh-untested',
      'info',
      `SSH: ${untested.join(', ')} ${many ? 'are' : 'is'} not tested yet — press Test in System → SSH to let the agent use ${many ? 'them' : 'it'}.`,
    ]);
  }
  return { session, notices };
}

/** The sandbox hides the hub's folders: show it the session's ssh folder, read-only. */
function sshWrap(wrap: RunContext['wrap'], ssh: SessionSsh | null): RunContext['wrap'] {
  if (!wrap || !ssh) return wrap;
  return (cmd, args) => {
    const [bin, full] = wrap(cmd, args);
    const at = full.indexOf('--');
    return [bin, [...full.slice(0, at), '--ro-bind', ssh.mount, ssh.mount, ...full.slice(at)]];
  };
}

/** The raw agent output of a turn, appended to the session's log file. */
interface TurnLog {
  raw(line: string): void;
  /** The turn is over: close the stream (a straggler line is still appended); `after` runs once it is flushed. */
  close(after?: () => void): void;
}

const sessionLogFile = (sessionId: string) => join(config.logsDir, `${sessionId}.jsonl`);

/** A deleted session's raw agent output goes with it. */
export function removeSessionLog(sessionId: string) {
  try {
    rmSync(sessionLogFile(sessionId), { force: true });
  } catch {}
}

function openTurnLog(sessionId: string): TurnLog {
  // an append stream for the whole turn (a sync write per line would block the event loop)
  const logFile = sessionLogFile(sessionId);
  let log: WriteStream | null = null;
  let over = false;
  return {
    raw(line) {
      if (over) {
        // a straggler after the turn ended (rare): append directly, don't reopen a stream nobody closes
        try {
          appendFileSync(logFile, line + '\n');
        } catch {}
        return;
      }
      if (!log) {
        log = createWriteStream(logFile, { flags: 'a' });
        // a failed log write must never break the turn
        log.on('error', () => {});
      }
      log.write(line + '\n');
    },
    close(after) {
      over = true;
      if (log) log.end(after);
      else after?.();
      log = null;
    },
  };
}

/** The turn's events and status: persisted, broadcast, and nothing at all once the turn is retired. */
function turnFeed(sessionId: string, turn: ActiveTurn): Pick<RunContext, 'put' | 'patch' | 'get' | 'setStatus'> {
  let seq = events.nextSeq(sessionId);
  const cache = new Map<string, HubEvent>();
  const get = (uid: string) => cache.get(uid) ?? events.get(sessionId, uid);
  const put = (uid: string, body: EventBody, opts?: { persist?: boolean }) => {
    if (turn.retired) return;
    const prev = get(uid);
    const ev = { ...body, uid, seq: prev?.seq ?? seq++, ts: prev?.ts ?? new Date().toISOString() } as HubEvent;
    cache.set(uid, ev);
    if (opts?.persist !== false) events.put(sessionId, ev);
    bus.emitSession(sessionId, { type: 'event', event: ev });
    if (body.kind === 'result') {
      // the agent has answered: the turn is over for the user, even if the process lingers;
      // a turn that ends with a result is idle even when the answer is an error (API Error 529)
      turn.answered = true;
      finishTurn(sessionId, false);
    } else if (turn.answered && !prev && WORK_KINDS.has(body.kind)) {
      // it came back on its own (a background task finished)
      turn.answered = false;
      setSessionStatus(sessionId, 'running');
    }
  };
  return {
    put,
    patch(uid, patch, opts) {
      const prev = get(uid);
      if (!prev) return;
      const { uid: _u, seq: _s, ts: _t, ...body } = prev;
      put(uid, { ...body, ...patch } as EventBody, opts);
    },
    get,
    setStatus(st) {
      if (turn.retired) return;
      if (st === 'running' || st === 'waiting') turn.answered = false;
      setSessionStatus(sessionId, st);
    },
  };
}

/**
 * Start the session's agent for the turn. `release` frees what the turn holds (log, SSH) once
 * the process is gone — or at once when it can't start.
 */
function launch(sessionId: string, kind: string, ctx: RunContext, turn: ActiveTurn, release: () => void): Session {
  let handle: RunHandle;
  try {
    const adapter = findAgent(kind)?.adapter;
    if (!adapter) throw new Error(`Agent “${kind}” is not supported anymore — start a new session`);
    handle = adapter.start(ctx);
  } catch (err) {
    ctx.put(`err:${Date.now()}`, { kind: 'notice', level: 'error', text: (err as Error).message });
    setSessionStatus(sessionId, 'error');
    release();
    return sessions.get(sessionId)!;
  }
  turn.handle = handle;
  active.set(sessionId, turn);

  handle.done.finally(() => {
    release();
    // a retired process leaves the session to the turn that replaced it
    if (turn.retired || active.get(sessionId) !== turn) return;
    active.delete(sessionId);
    const all = events.list(sessionId);
    const last = all[all.length - 1];
    finishTurn(sessionId, last?.kind === 'notice' && last.level === 'error');
  });

  return sessions.get(sessionId)!;
}

/** The turn is over (answered, or its process is gone): idle or error, a kanban card to review. */
function finishTurn(sessionId: string, failed: boolean) {
  setSessionStatus(sessionId, failed ? 'error' : 'idle');
  turnEnded(sessionId);
  // The session was started from a kanban card — when it finishes, the card goes to review
  const s = sessions.get(sessionId);
  if (s?.cardId && !failed) {
    const card = cards.get(s.cardId);
    if (card?.column === 'doing') cards.update(card.id, { column: 'review' });
  }
}

/** Stop the session's agent. One that has already answered is stopped quietly. */
export function stopSession(sessionId: string): boolean {
  const t = active.get(sessionId);
  if (!t) return false;
  if (t.answered) retire(sessionId);
  else t.handle.stop();
  return true;
}

/**
 * Where the hub adds an event of its own to a session: the running turn's feed (its sequence
 * numbers), else straight to the store and the stream.
 */
export function sessionFeed(sessionId: string): Pick<RunContext, 'put' | 'patch' | 'get' | 'setStatus'> {
  const t = active.get(sessionId);
  if (t?.feed && !t.retired) return t.feed;
  const put = (uid: string, body: EventBody) => {
    const prev = events.get(sessionId, uid);
    const ev = { ...body, uid, seq: prev?.seq ?? events.nextSeq(sessionId), ts: prev?.ts ?? new Date().toISOString() } as HubEvent;
    events.put(sessionId, ev);
    bus.emitSession(sessionId, { type: 'event', event: ev });
  };
  return {
    put,
    patch(uid, patch) {
      const prev = events.get(sessionId, uid);
      if (!prev) return;
      const { uid: _u, seq: _s, ts: _t, ...body } = prev;
      put(uid, { ...body, ...patch } as EventBody);
    },
    get: (uid) => events.get(sessionId, uid) ?? undefined,
    setStatus() {},
  };
}

export function respondApproval(sessionId: string, requestId: string, d: ApprovalDecision): boolean {
  const t = active.get(sessionId);
  if (!t) return false;
  return t.handle.respond(requestId, d);
}

/** Hub exit: the feed shows "interrupted by restart", not "stopped" (nothing for an answered turn). */
export function stopAll() {
  for (const t of active.values()) {
    if (t.answered) t.retired = true;
    t.handle.stop('shutdown');
  }
}
