import { childEnv } from '../config.ts';
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { AgentKind, ApprovalDecision, HubEvent, PermissionMode } from '@hubness/shared';
import { kv } from '../db/index.ts';
import { stopNotice, type AgentAdapter, type McpServerSpec, type RunContext, type RunHandle, type StopReason } from './types.ts';
import { isModelImage } from '../attachments.ts';
import { exitNotice, truncateOutput, type Json } from './kit.ts';
import { readFileSync } from 'node:fs';

/**
 * Shared ACP (Agent Client Protocol) client: JSON-RPC 2.0 over stdio.
 * Turn: initialize → session/new | session/load (resume) → model and mode →
 * session/prompt. Streaming via session/update notifications, permissions via
 * session/request_permission requests.
 *
 * Everything that differs between agents (launch command, how to pass MCP, how to enable
 * no-prompt mode) is described in AcpSpec; the client itself is agent-agnostic.
 */

export interface AcpSpec {
  kind: AgentKind;
  /** Name used in error messages. */
  label: string;
  /** Command that launches the agent's ACP server. */
  command(ctx: RunContext, mode: PermissionMode): { cmd: string; args: string[]; env?: Record<string, string> };
  /** Pass hub MCP servers as the ACP mcpServers parameter (otherwise the agent gets them itself via command/env). */
  mcpViaParam: boolean;
  /** _meta for session/new and session/load (e.g. Grok's yolo mode). */
  sessionMeta?(mode: PermissionMode): Json | undefined;
  /** Agent mode id (session/set_mode) for our permission mode, if the agent declares it. */
  modeIds?: Partial<Record<PermissionMode, string>>;
  /** The agent applies permission modes itself (via config); no client-side policy needed. */
  nativePermissions?: boolean;
  /**
   * Service session update (session_info_update) → a line for the feed:
   * e.g. the agent retrying a request after a provider error. null: don't show.
   */
  describeInfo?(update: Json): { retry: string; error: string } | null;
  /** Extra setup after creating/loading a session. */
  afterSession?(call: (method: string, params: Json) => Promise<any>, sessionId: string, mode: PermissionMode): Promise<void>;
}

/** Models the agent declared in the last session (for selection in the UI). */
export const modelsKey = (kind: AgentKind) => `models:${kind}`;

function rememberModels(kind: AgentKind, r: Json) {
  const opt = (r?.configOptions as Json[] | undefined)?.find((o) => o.id === 'model');
  const fromConfig = (opt?.options as Json[] | undefined)?.flatMap((o) =>
    Array.isArray(o.options) ? o.options.map((x: Json) => x.value) : [o.value],
  );
  const fromModels = (r?.models?.availableModels as Json[] | undefined)?.map((m) => m.modelId);
  const list = (fromConfig?.length ? fromConfig : fromModels)?.filter((x): x is string => typeof x === 'string');
  if (list?.length) kv.set(modelsKey(kind), list);
}

function currentModel(r: Json): string | undefined {
  return r?.configOptions?.find((o: Json) => o.id === 'model')?.currentValue ?? r?.models?.currentModelId;
}

/**
 * Agent tools → canonical names/fields the UI understands.
 * title can be either the tool name (write) or the command itself (bash),
 * so look at the input fields first.
 */
function detectTool(title: string, raw: Json): string {
  const t = (title || '').toLowerCase();
  if (['write', 'edit', 'read', 'bash', 'grep', 'glob', 'webfetch', 'todowrite', 'task', 'list'].includes(t)) return t;
  if (typeof raw.command === 'string' || Array.isArray(raw.command)) return 'bash';
  if (raw.oldString !== undefined || raw.old_string !== undefined) return 'edit';
  if (raw.content !== undefined && (raw.filePath ?? raw.path ?? raw.file_path)) return 'write';
  if (Array.isArray(raw.todos)) return 'todowrite';
  if (raw.url) return 'webfetch';
  if (raw.pattern) return raw.include || raw.path ? 'grep' : 'glob';
  if (raw.filePath ?? raw.file_path) return 'read';
  return t;
}

export function normalizeTool(title: string, raw: Json): { name: string; input: Json } {
  // Grok calls MCP tools through a meta-tool: search and call by name
  if (raw.variant === 'UseTool' && typeof raw.tool_name === 'string') return normalizeTool(raw.tool_name, raw.tool_input ?? {});
  if (raw.variant === 'SearchTool') return { name: 'ToolSearch', input: { query: raw.query } };
  if (raw.variant === 'ListDir') return { name: 'LS', input: { path: raw.target_directory } };
  // hub MCP tools: map to the same names as in Claude Code
  if (/open_pane/.test(title) || (raw.kind && raw.target && ['url', 'file', 'diff'].includes(raw.kind)))
    return { name: 'mcp__hub__open_pane', input: raw };
  if (/close_pane/.test(title)) return { name: 'mcp__hub__close_pane', input: raw };
  const t = detectTool(title, raw);
  const path = raw.filePath ?? raw.path ?? raw.file_path;
  switch (t) {
    case 'write':
      return { name: 'Write', input: { file_path: path, content: raw.content } };
    case 'edit':
      return {
        name: 'Edit',
        input: { file_path: path, old_string: raw.oldString ?? raw.old_string, new_string: raw.newString ?? raw.new_string },
      };
    case 'read':
      return { name: 'Read', input: { file_path: path } };
    case 'bash':
      return {
        name: 'Bash',
        input: { command: Array.isArray(raw.command) ? raw.command.join(' ') : raw.command, description: raw.description },
      };
    case 'grep':
      return { name: 'Grep', input: { pattern: raw.pattern, path: raw.path } };
    case 'glob':
      return { name: 'Glob', input: { pattern: raw.pattern } };
    case 'webfetch':
      return { name: 'WebFetch', input: { url: raw.url } };
    case 'todowrite':
      return { name: 'TodoWrite', input: { todos: raw.todos } };
    case 'task':
      return { name: 'Task', input: { description: raw.description ?? raw.prompt } };
    default:
      return { name: title && title.length <= 40 ? title : 'Tool', input: raw };
  }
}

/** ACP content of type diff → an edit in our format (if there is no tool input). */
function diffTool(content: unknown): { name: string; input: Json } | null {
  if (!Array.isArray(content)) return null;
  const d = content.find((c: Json) => c?.type === 'diff');
  if (!d) return null;
  return d.oldText
    ? { name: 'Edit', input: { file_path: d.path, old_string: d.oldText, new_string: d.newText } }
    : { name: 'Write', input: { file_path: d.path, content: d.newText } };
}

function contentText(content: unknown): string {
  if (!Array.isArray(content)) return '';
  const s = content
    .map((c: Json) => {
      if (c?.type === 'content' && c.content?.type === 'text') return c.content.text;
      if (c?.type === 'diff') return `diff ${c.path}`;
      return '';
    })
    .filter(Boolean)
    .join('\n');
  return truncateOutput(s);
}

const WRITE_KINDS = ['edit', 'delete', 'move'];

/**
 * Client-side policy for agents that have no modes of their own:
 * allow/deny: answer immediately; ask: ask the user.
 */
function autoDecision(mode: PermissionMode, toolKind: string | undefined): 'allow' | 'deny' | 'ask' {
  if (mode === 'bypass') return 'allow';
  const writes = WRITE_KINDS.includes(toolKind ?? '');
  if (mode === 'acceptEdits' && writes) return 'allow';
  if (mode === 'plan' && writes) return 'deny';
  return 'ask';
}

/** Session history recap for an agent that can't load its own sessions. */
function transcript(history: HubEvent[]): string {
  const lines: string[] = [];
  for (const e of history) {
    if (e.kind === 'user') lines.push(`User: ${e.text}`);
    else if (e.kind === 'text' && e.text.trim()) lines.push(`Assistant: ${e.text}`);
  }
  const s = lines.join('\n\n');
  return s.length > 30_000 ? '…\n' + s.slice(-30_000) : s;
}

/**
 * ACP `mcpServers`: stdio servers always; http / sse ones only when the agent says it takes
 * them (`mcpCapabilities`), else they are left out.
 */
export const mcpParam = (servers: McpServerSpec[], caps: { http?: boolean; sse?: boolean } = {}): Record<string, unknown>[] =>
  servers.flatMap((m): Record<string, unknown>[] => {
    if (m.transport === 'http' || m.transport === 'sse') {
      if (!caps[m.transport]) return [];
      return [{ type: m.transport, name: m.name, url: m.url ?? '', headers: Object.entries(m.headers ?? {}).map(([name, value]) => ({ name, value })) }];
    }
    return [{ name: m.name, command: m.command, args: m.args, env: Object.entries(m.env).map(([name, value]) => ({ name, value })) }];
  });

/** After the agent's process closed with calls in flight: how long run() has to end the turn itself. */
const CLOSE_GRACE_MS = 1000;
/** An agent that ignores SIGTERM is killed after this long. */
const KILL_GRACE_MS = 3000;

export function createAcpAdapter(spec: AcpSpec): AgentAdapter {
  return {
    start: (ctx: RunContext): RunHandle => new AcpRun(spec, ctx).handle(),
  };
}

/**
 * One turn of an ACP agent: its process, the JSON-RPC client over its stdio, the feed it
 * writes, and the turn's lifecycle (run → end; stop; approvals).
 */
class AcpRun {
  private readonly spec: AcpSpec;
  private readonly ctx: RunContext;
  private readonly mode: PermissionMode;
  /** The launched command (for the spawn error). */
  private readonly cmd: string;
  private readonly child: ChildProcessWithoutNullStreams;

  private nextId = 0;
  private readonly calls = new Map<number, { resolve: (v: any) => void; reject: (e: any) => void }>();

  private sessionId: string | null;
  private isNew: boolean;
  private replaying = false; // session/load replays history; don't show it
  private stopped = false;
  private stopReason: StopReason = 'user';
  private finished = false;
  /** The turn has ended (end() ran): a close after it is not an agent crash. */
  private settled = false;
  /** The process has closed: the close handler has reported the crash. */
  private exited = false;
  // last provider error the agent reported during retries (its text is clearer than the final one)
  private lastProviderError: string | null = null;
  private model: string | undefined;
  private readonly stderr: string[] = [];
  private readonly started = Date.now();
  private readonly runTag = Date.now().toString(36);
  private textBlock: { uid: string; text: string } | null = null;
  private thoughtBlock: { uid: string; text: string } | null = null;
  private blockN = 0;
  private readonly pending = new Map<number, Json>(); // jsonrpc id of the permission request → params
  private killTimer: NodeJS.Timeout | null = null;
  private readonly toolInput = new Map<string, { name: string; input: Json }>();
  // extra folders (group repositories) only for agents that declare them
  // (sessionCapabilities.additionalDirectories); the rest see them via
  // symlinks in cwd (group workspace)
  private extraDirsSupported = false;
  /** What MCP transports besides stdio the agent takes (initialize → agentCapabilities.mcpCapabilities). */
  private mcpCaps: { http?: boolean; sse?: boolean } = {};

  constructor(spec: AcpSpec, ctx: RunContext) {
    this.spec = spec;
    this.ctx = ctx;
    this.mode = ctx.session.agent.permissionMode ?? 'ask';
    const base = spec.command(ctx, this.mode);
    const [cmd, args] = ctx.wrap ? ctx.wrap(base.cmd, base.args) : [base.cmd, base.args];
    this.cmd = cmd;
    this.child = spawn(cmd, args, {
      cwd: ctx.cwd,
      env: { ...childEnv(), ...ctx.env, ...base.env },
      stdio: ['pipe', 'pipe', 'pipe'],
      detached: true,
    });
    this.sessionId = ctx.session.agentSessionId;
    this.isNew = !this.sessionId;
    this.model = ctx.session.agent.model;
    // EPIPE from an agent that exited right away must not crash the hub (the exit handler reports it)
    this.child.stdin.on('error', () => {});
    createInterface({ input: this.child.stdout }).on('line', (line) => this.onLine(line));
    this.child.stderr.on('data', (d: Buffer) => this.onStderr(d));
  }

  /** Start the turn; the handle the runtime keeps for it. */
  handle(): RunHandle {
    return {
      done: this.lifecycle(),
      stop: (reason: StopReason = 'user') => this.stop(reason),
      respond: (requestId: string, d: ApprovalDecision) => this.respond(requestId, d),
    };
  }

  // ---------- JSON-RPC ----------

  private send(obj: Json) {
    return this.child.stdin.writable && this.child.stdin.write(JSON.stringify(obj) + '\n');
  }

  private call(method: string, params: Json): Promise<any> {
    return new Promise<any>((resolve, reject) => {
      // nobody is left to answer: a call made after the exit (a fallback after a failed one) must not hang the turn
      if (this.exited) return reject(new Error(`${this.spec.label} exited`));
      const id = ++this.nextId;
      this.calls.set(id, { resolve, reject });
      this.send({ jsonrpc: '2.0', id, method, params });
    });
  }

  private onLine(line: string) {
    if (!line.trim()) return;
    let m: Json;
    try {
      m = JSON.parse(line);
    } catch {
      this.ctx.raw(line);
      return;
    }
    const isChunk = m.method === 'session/update' && /_chunk$/.test(m.params?.update?.sessionUpdate ?? '');
    if (!isChunk && !this.replaying) this.ctx.raw(line);
    if (m.id !== undefined && !m.method) {
      const h = this.calls.get(m.id);
      this.calls.delete(m.id);
      if (m.error) h?.reject(m.error);
      else h?.resolve(m.result);
      return;
    }
    if (m.method === 'session/update') return this.onUpdate(m.params?.update ?? {});
    if (m.method === 'session/request_permission') return this.onPermission(m.id, m.params ?? {});
    if (m.id !== undefined) this.send({ jsonrpc: '2.0', id: m.id, error: { code: -32601, message: 'Method not found' } });
  }

  private onStderr(d: Buffer) {
    const s = d.toString();
    this.ctx.raw(`[stderr] ${s.trimEnd()}`);
    this.stderr.push(s);
    if (this.stderr.length > 50) this.stderr.shift();
  }

  // ---------- the feed ----------

  private flushText() {
    if (this.textBlock) this.ctx.put(this.textBlock.uid, { kind: 'text', text: this.textBlock.text, streaming: false });
    this.textBlock = null;
  }

  private flushThought() {
    if (this.thoughtBlock?.text.trim()) this.ctx.put(this.thoughtBlock.uid, { kind: 'thinking', text: this.thoughtBlock.text });
    this.thoughtBlock = null;
  }

  private onUpdate(u: Json) {
    if (this.replaying) return;
    switch (u.sessionUpdate) {
      case 'agent_message_chunk': {
        this.flushThought();
        const piece = u.content?.type === 'text' ? u.content.text : '';
        if (!this.textBlock) this.textBlock = { uid: `t:${this.runTag}:${++this.blockN}`, text: '' };
        this.textBlock.text += piece ?? '';
        this.ctx.put(this.textBlock.uid, { kind: 'text', text: this.textBlock.text, streaming: true }, { persist: false });
        break;
      }
      case 'agent_thought_chunk': {
        this.flushText();
        if (!this.thoughtBlock) this.thoughtBlock = { uid: `th:${this.runTag}:${++this.blockN}`, text: '' };
        this.thoughtBlock.text += u.content?.text ?? '';
        break;
      }
      case 'tool_call':
      case 'tool_call_update':
        return this.onToolCall(u);
      case 'session_info_update': {
        const info = this.spec.describeInfo?.(u);
        if (info) {
          this.lastProviderError = info.error;
          this.ctx.put(`retry:${this.runTag}`, { kind: 'notice', level: 'info', text: info.retry });
        }
        break;
      }
      case 'plan': {
        const todos = (u.entries ?? []).map((e: Json) => ({ content: e.content, status: e.status }));
        this.ctx.put(`plan:${this.runTag}`, { kind: 'tool', toolId: `plan:${this.runTag}`, name: 'TodoWrite', input: { todos }, status: 'ok' });
        break;
      }
    }
  }

  private onToolCall(u: Json) {
    this.flushText();
    this.flushThought();
    const uid = `tool:${u.toolCallId}`;
    const prev = this.ctx.get(uid);
    const hasInput = u.rawInput && Object.keys(u.rawInput).length > 0;
    let norm = hasInput
      ? normalizeTool(u.title ?? (prev?.kind === 'tool' ? prev.name.toLowerCase() : ''), u.rawInput)
      : this.toolInput.get(u.toolCallId) ?? diffTool(u.content) ?? normalizeTool(u.title ?? '', {});
    // input has no path/edit text but there is a diff: take the edit from it
    const diff = diffTool(u.content);
    if (diff && (norm.name === 'Edit' || norm.name === 'Write') && !norm.input.new_string && norm.input.content === undefined) norm = diff;
    const known = hasInput || this.toolInput.has(u.toolCallId) || Boolean(diff);
    if (known) this.toolInput.set(u.toolCallId, norm);
    const status = u.status === 'completed' ? 'ok' : u.status === 'failed' ? 'error' : prev?.kind === 'tool' ? prev.status : 'running';
    const output = contentText(u.content) || (prev?.kind === 'tool' ? prev.output : undefined);
    const keepPrev = prev?.kind === 'tool' && !known;
    this.ctx.put(uid, {
      kind: 'tool',
      toolId: u.toolCallId,
      name: keepPrev ? prev.name : norm.name,
      input: keepPrev ? prev.input : norm.input,
      status: prev?.kind === 'tool' && prev.status === 'denied' ? 'denied' : status,
      output,
    });
  }

  // ---------- permissions ----------

  private answer(id: number, params: Json, decision: 'allow' | 'deny') {
    const options: Json[] = params.options ?? [];
    const want = decision === 'allow' ? ['allow_once', 'allow_always'] : ['reject_once', 'reject_always'];
    const opt = want.map((k) => options.find((o) => o.kind === k)).find(Boolean);
    this.send({
      jsonrpc: '2.0',
      id,
      result: opt ? { outcome: { outcome: 'selected', optionId: opt.optionId } } : { outcome: { outcome: 'cancelled' } },
    });
    if (decision === 'deny' && params.toolCall?.toolCallId) this.ctx.patch(`tool:${params.toolCall.toolCallId}`, { status: 'denied' } as any);
  }

  /** The tool a permission request is about, in our names. */
  private permissionTool(tc: Json): { name: string; input: Json } {
    return tc.rawInput && Object.keys(tc.rawInput).length
      ? normalizeTool(this.toolInput.get(tc.toolCallId)?.name.toLowerCase() ?? tc.title ?? tc.kind ?? '', tc.rawInput)
      : this.toolInput.get(tc.toolCallId) ?? diffTool(tc.content) ?? { name: tc.title ?? 'tool', input: {} };
  }

  private onPermission(id: number, params: Json) {
    const tc = params.toolCall ?? {};
    if (this.replaying) return this.answer(id, params, 'deny');
    const norm = this.permissionTool(tc);
    // hub tools (pane) don't change anything: like Claude Code, no prompt
    if (norm.name.startsWith('mcp__hub__')) return this.answer(id, params, 'allow');
    if (!this.spec.nativePermissions) {
      const auto = autoDecision(this.mode, tc.kind);
      if (auto !== 'ask') return this.answer(id, params, auto);
    }
    this.flushText();
    this.pending.set(id, params);
    this.ctx.put(`ap:${id}:${this.runTag}`, {
      kind: 'approval',
      requestId: `${id}:${this.runTag}`,
      toolName: norm.name,
      input: norm.input,
      status: 'pending',
    });
    this.ctx.setStatus('waiting');
  }

  private respond(requestId: string, d: ApprovalDecision): boolean {
    const id = Number(requestId.split(':')[0]);
    const params = this.pending.get(id);
    // the run tag matters: a new process restarts JSON-RPC ids, so 0:<old run> must not answer 0:<this run>
    if (!params || requestId !== `${id}:${this.runTag}`) return false;
    this.pending.delete(id);
    this.answer(id, params, d.decision);
    this.ctx.patch(`ap:${requestId}`, { status: d.decision === 'allow' ? 'allowed' : 'denied', reason: d.reason } as any);
    if (this.pending.size === 0) this.ctx.setStatus('running');
    return true;
  }

  // ---------- the turn ----------

  private sessionParams() {
    const meta = this.spec.sessionMeta?.(this.mode);
    return {
      cwd: this.ctx.cwd,
      mcpServers: this.spec.mcpViaParam ? mcpParam(this.ctx.mcpServers, this.mcpCaps) : [],
      ...(this.extraDirsSupported && this.ctx.extraDirs.length ? { additionalDirectories: this.ctx.extraDirs } : {}),
      ...(meta ? { _meta: meta } : {}),
    };
  }

  /** initialize → session → model and mode → prompt → result. */
  private async run() {
    const init = await this.call('initialize', {
      protocolVersion: 1,
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
    });
    this.extraDirsSupported = Boolean(init?.agentCapabilities?.sessionCapabilities?.additionalDirectories);
    this.mcpCaps = { http: Boolean(init?.agentCapabilities?.mcpCapabilities?.http), sse: Boolean(init?.agentCapabilities?.mcpCapabilities?.sse) };
    const skipped = this.ctx.mcpServers.filter((m) => (m.transport === 'http' || m.transport === 'sse') && !this.mcpCaps[m.transport]).map((m) => m.name);
    if (this.spec.mcpViaParam && skipped.length)
      this.ctx.put(`mcp-skipped:${Date.now()}`, { kind: 'notice', level: 'info', text: `${this.spec.label} takes no remote MCP servers: ${skipped.join(', ')} not available in this turn.` });
    // images go to the model only if the agent says it takes them; otherwise just the path
    const imagesSupported = Boolean(init?.agentCapabilities?.promptCapabilities?.image);
    if (this.ctx.attachments.length)
      this.ctx.raw(JSON.stringify({ hub: 'promptCapabilities', value: init?.agentCapabilities?.promptCapabilities ?? null }));
    const { r, preface } = await this.openSession(Boolean(init?.agentCapabilities?.loadSession));
    const sid = this.sessionId!;
    rememberModels(this.spec.kind, r);
    if (!this.model) this.model = currentModel(r);
    await this.configureSession(sid, r);
    // system context (manifest) goes into the first message of a new session
    const head = this.isNew && this.ctx.systemPrompt ? `${this.ctx.systemPrompt}\n\n---\n\n` : '';
    const images = imagesSupported ? this.images() : [];
    const res = await this.call('session/prompt', { sessionId: sid, prompt: [{ type: 'text', text: head + preface + this.ctx.prompt }, ...images] });
    this.flushThought();
    this.flushText();
    this.finished = true;
    this.ctx.put(`res:${this.runTag}`, {
      kind: 'result',
      ok: res?.stopReason === 'end_turn' || res?.stopReason === 'max_tokens',
      stopped: res?.stopReason === 'cancelled' || undefined,
      durationMs: Date.now() - this.started,
      model: this.model,
    });
  }

  /**
   * Resume the agent's session (session/load, its replay hidden) or start one (session/new).
   * An agent that can't load sessions continues in a new one, with a recap in `preface`.
   */
  private async openSession(canLoad: boolean): Promise<{ r: Json; preface: string }> {
    if (this.sessionId && canLoad) {
      this.replaying = true;
      try {
        return { r: (await this.call('session/load', { sessionId: this.sessionId, ...this.sessionParams() })) ?? {}, preface: '' };
      } finally {
        this.replaying = false;
      }
    }
    let preface = '';
    if (this.sessionId) {
      // everything before the message being sent now (the last user event)
      const hist = this.ctx.history();
      const cut = hist.map((e) => e.kind).lastIndexOf('user');
      const prev = transcript(cut >= 0 ? hist.slice(0, cut) : hist);
      if (prev) preface = `Earlier conversation in this session (for context):\n\n${prev}\n\n---\n\n`;
      this.isNew = true;
    }
    const r = await this.call('session/new', this.sessionParams());
    this.sessionId = r.sessionId as string;
    this.ctx.setAgentSessionId(this.sessionId);
    return { r, preface };
  }

  /** The session's model and mode, then the agent's own setup. */
  private async configureSession(sid: string, r: Json) {
    if (this.ctx.session.agent.model) {
      const value = this.ctx.session.agent.model;
      await this.call('session/set_config_option', { sessionId: sid, configId: 'model', value }).catch(() =>
        this.call('session/set_model', { sessionId: sid, modelId: value }),
      );
    }
    const modeId = this.spec.modeIds?.[this.mode];
    const available: Json[] = r.modes?.availableModes ?? [];
    if (modeId && available.some((m) => m.id === modeId)) await this.call('session/set_mode', { sessionId: sid, modeId }).catch(() => {});
    await this.spec.afterSession?.((method, params) => this.call(method, params), sid, this.mode);
  }

  /** Attached images as ACP prompt content (an unreadable file is left out). */
  private images(): Json[] {
    return this.ctx.attachments.filter(isModelImage).flatMap((f) => {
      try {
        return [{ type: 'image', mimeType: f.mime, data: readFileSync(f.path).toString('base64') }];
      } catch {
        return [];
      }
    });
  }

  /** Run the turn; resolves once it has ended and the agent is told to go. */
  private lifecycle(): Promise<void> {
    return new Promise<void>((resolve) => {
      this.child.on('error', (err) => {
        this.ctx.put(`err:spawn:${this.runTag}`, {
          kind: 'notice',
          level: 'error',
          text: `Failed to start ${this.spec.label} (${this.cmd}): ${err.message}`,
        });
        this.end(resolve);
      });
      this.child.on('close', (code) => this.onClose(code, resolve));
      this.run()
        .catch((err: Json) => this.onRunError(err))
        .finally(() => {
          if (this.stopped) this.ctx.put(`stop:${this.runTag}`, { kind: 'notice', level: 'info', text: stopNotice(this.stopReason) });
          this.end(resolve);
        });
    });
  }

  private onRunError(err: Json) {
    this.flushText();
    // exited: the close handler has already reported the crash
    if (this.stopped || this.exited) return;
    const msg = err?.message ?? String(err);
    this.ctx.put(`err:${this.runTag}`, { kind: 'notice', level: 'error', text: this.lastProviderError ? `${msg}\n${this.lastProviderError}` : msg });
  }

  private onClose(code: number | null, resolve: () => void) {
    // settled: the hub stopped the process (after an error or a response); this is not an agent crash
    if (!this.finished && !this.stopped && !this.settled) {
      this.ctx.put(`err:exit:${this.runTag}`, { kind: 'notice', level: 'error', text: exitNotice(this.spec.label, code, this.stderr.join('')) });
    }
    this.exited = true;
    // calls the agent will never answer: fail them so run() ends the turn (and says Stopped)
    const inFlight = this.calls.size > 0;
    for (const h of this.calls.values()) h.reject(new Error(`${this.spec.label} exited`));
    this.calls.clear();
    if (!inFlight) return this.end(resolve);
    // run() ends the turn in its own finally (the Stopped notice comes first); should it ever
    // not get there, the turn still ends: a dead process never leaves a session running
    setTimeout(() => this.end(resolve), CLOSE_GRACE_MS).unref();
  }

  /** End of the turn (once): expire pending approvals, stop the agent. */
  private end(resolve: () => void) {
    if (this.settled) return;
    this.settled = true;
    for (const id of this.pending.keys()) this.ctx.patch(`ap:${id}:${this.runTag}`, { status: 'expired' } as any);
    this.pending.clear();
    this.kill();
    resolve();
  }

  /** SIGTERM to the agent's process group; SIGKILL if it is still there a few seconds later. */
  private kill() {
    const pid = this.child.pid;
    if (!pid) return;
    try {
      process.kill(-pid, 'SIGTERM');
    } catch {}
    if (this.killTimer) return;
    this.killTimer = setTimeout(() => {
      try {
        if (this.child.exitCode === null && this.child.signalCode === null) process.kill(-pid, 'SIGKILL');
      } catch {}
    }, KILL_GRACE_MS);
    this.killTimer.unref();
  }

  private stop(reason: StopReason) {
    this.stopped = true;
    this.stopReason = reason;
    if (this.sessionId) this.send({ jsonrpc: '2.0', method: 'session/cancel', params: { sessionId: this.sessionId } });
    // the hub exits in 300 ms: a delayed kill would never run and leave the agent orphaned
    if (reason === 'shutdown') this.kill();
    else setTimeout(() => this.kill(), 1500).unref();
  }
}
