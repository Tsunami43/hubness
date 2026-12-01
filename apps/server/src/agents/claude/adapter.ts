import { hubToolNames } from '../../hub-tools-spec.ts';
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { ApprovalDecision, AskQuestion } from '@hubness/shared';
import { childEnv } from '../../config.ts';
import { exec } from '../../proc.ts';
import { recordClaudeLimits } from './harness.ts';
import { CLAUDE_BIN, claudeProfile, profileEnv } from './accounts.ts';
import { stopNotice, type AgentAdapter, type RunContext, type RunHandle, type StopReason } from '../types.ts';
import { isModelImage } from '../../attachments.ts';
import { exitNotice, truncateOutput, type Json } from '../kit.ts';
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { runtimeBase } from '../../ssh.ts';

/**
 * Claude Code CLI adapter.
 * Protocol: `claude -p` with stream-json for input and output; permissions go through
 * control_request/can_use_tool on stdout and control_response on stdin
 * (`--permission-prompt-tool stdio`). Resume — `--resume <session_id>`.
 */

function buildArgs(ctx: RunContext, mcpFile: string | null): string[] {
  const a = ctx.session.agent;
  const args = [
    '-p',
    '--verbose',
    '--output-format=stream-json',
    '--input-format=stream-json',
    '--include-partial-messages',
    '--permission-prompt-tool',
    'stdio',
  ];
  if (a.model) args.push('--model', a.model);
  switch (a.permissionMode ?? 'ask') {
    case 'bypass':
      args.push('--dangerously-skip-permissions');
      break;
    case 'acceptEdits':
      args.push('--permission-mode', 'acceptEdits');
      break;
    case 'plan':
      args.push('--permission-mode', 'plan');
      break;
    default:
      args.push('--permission-mode', 'default');
  }
  for (const d of ctx.extraDirs) args.push('--add-dir', d);
  if (ctx.systemPrompt) args.push('--append-system-prompt', ctx.systemPrompt);
  if (mcpFile) {
    args.push('--mcp-config', mcpFile);
    // the pane tools only show something; a hub_* change asks in the hub's own card — no prompt of the agent's
    args.push('--allowedTools', ...ctx.mcpServers.filter((m) => m.name === 'hub').flatMap((m) => [`mcp__${m.name}__open_pane`, `mcp__${m.name}__close_pane`, ...hubToolNames(m.name)]));
  }
  if (ctx.session.agentSessionId) args.push('--resume', ctx.session.agentSessionId);
  return args;
}

function stringifyToolOutput(content: unknown): string {
  let s: string;
  if (typeof content === 'string') s = content;
  else if (Array.isArray(content))
    s = content
      .map((c: Json) => (c?.type === 'text' ? c.text : c?.type === 'image' ? '[image]' : JSON.stringify(c)))
      .join('\n');
  else s = JSON.stringify(content ?? '');
  return truncateOutput(s);
}

export const claudeAdapter: AgentAdapter = {
  start: (ctx: RunContext): RunHandle => new ClaudeRun(ctx).handle(),
};

/**
 * The MCP config of one agent process: a 0600 file in a private folder under the runtime folder.
 * Its env carries the hub's tokens, and any local user can read a command line, so it never goes there.
 */
interface McpConfig {
  dir: string;
  file: string;
}

function writeMcpConfig(ctx: RunContext): McpConfig | null {
  if (!ctx.mcpServers.length) return null;
  const dir = join(runtimeBase(), `mcp-${randomUUID().slice(0, 12)}`);
  mkdirSync(dir, { mode: 0o700 });
  const file = join(dir, 'mcp.json');
  const mcpServers = Object.fromEntries(
    ctx.mcpServers.map((m) => [m.name, m.transport === 'http' || m.transport === 'sse' ? { type: m.transport, url: m.url, headers: m.headers ?? {} } : { command: m.command, args: m.args, env: m.env }]),
  );
  try {
    writeFileSync(file, JSON.stringify({ mcpServers }), { mode: 0o600, flag: 'wx' });
  } catch (e) {
    rmSync(dir, { recursive: true, force: true });
    throw e;
  }
  return { dir, file };
}

/** Launch the CLI (in the sandbox, if any) in its own process group: stop() kills the whole tree. */
function spawnCli(ctx: RunContext, mcp: McpConfig | null): ChildProcessWithoutNullStreams {
  let [cmd, args] = ctx.wrap ? ctx.wrap(CLAUDE_BIN, buildArgs(ctx, mcp?.file ?? null)) : [CLAUDE_BIN, buildArgs(ctx, mcp?.file ?? null)];
  // the sandbox hides the runtime folder: show it this one, read-only
  if (ctx.wrap && mcp) {
    const at = args.indexOf('--');
    args = [...args.slice(0, at), '--ro-bind', mcp.dir, mcp.dir, ...args.slice(at)];
  }
  return spawn(cmd, args, {
    cwd: ctx.cwd,
    env: { ...childEnv(), ...ctx.env, ...profileEnv(claudeProfile(ctx.session.agent.account)) },
    stdio: ['pipe', 'pipe', 'pipe'],
    detached: true,
  });
}

/** One turn of Claude Code: its process, the stream-json it writes, and the turn's lifecycle. */
class ClaudeRun {
  private readonly ctx: RunContext;
  private readonly mcp: McpConfig | null;
  private readonly child: ChildProcessWithoutNullStreams;

  private model: string | undefined;
  private apiKeySource: string | undefined; // 'none' means subscription OAuth login
  private limit: { window: string; utilization: number } | undefined;
  private gotResult = false;
  private stopped = false;
  private stopReason: StopReason = 'user';
  private readonly stderr: string[] = [];
  private readonly streamedMsgs = new Set<string>();
  private readonly deniedTools = new Set<string>();
  // control_requests awaiting a response: request_id → request data
  private readonly pending = new Map<string, Json>();
  // streaming: block index → event uid
  private curMsgId = '';
  private readonly blockUid = new Map<number, { uid: string; kind: 'text' | 'thinking'; text: string }>();

  constructor(ctx: RunContext) {
    this.ctx = ctx;
    this.mcp = writeMcpConfig(ctx);
    try {
      this.child = spawnCli(ctx, this.mcp);
    } catch (e) {
      // no process to wait for (spawn refuses e.g. a NUL in an argument): the config goes now
      if (this.mcp) rmSync(this.mcp.dir, { recursive: true, force: true });
      throw e;
    }
    // a CLI that dies right away (bad binary, crash on start) closes stdin: the write fails
    // with EPIPE, and an unhandled stream error would take the whole hub down — the exit
    // handler reports the failed turn instead
    this.child.stdin.on('error', () => {});
    createInterface({ input: this.child.stdout }).on('line', (line) => this.onLine(line));
    this.child.stderr.on('data', (d: Buffer) => this.onStderr(d));
  }

  /** Start the turn (its first message); the handle the runtime keeps for it. */
  handle(): RunHandle {
    const done = this.lifecycle();
    this.firstMessage();
    return {
      done,
      stop: (reason: StopReason = 'user') => this.stop(reason),
      respond: (requestId: string, d: ApprovalDecision) => this.respond(requestId, d),
    };
  }

  private send(obj: Json) {
    if (!this.child.stdin.writable) return;
    this.child.stdin.write(JSON.stringify(obj) + '\n');
  }

  /** The user message; images go to the model as content blocks (paths are in the text for everything else). */
  private firstMessage() {
    const images = this.ctx.attachments.filter(isModelImage).flatMap((a) => {
      try {
        return [{ type: 'image', source: { type: 'base64', media_type: a.mime, data: readFileSync(a.path).toString('base64') } }];
      } catch {
        return [];
      }
    });
    const prompt = this.ctx.prompt;
    this.send({ type: 'user', message: { role: 'user', content: images.length ? [{ type: 'text', text: prompt }, ...images] : prompt } });
  }

  private onStderr(d: Buffer) {
    const s = d.toString();
    this.ctx.raw(`[stderr] ${s.trimEnd()}`);
    this.stderr.push(s);
    if (this.stderr.length > 50) this.stderr.shift();
  }

  private onLine(line: string) {
    if (!line.trim()) return;
    let j: Json;
    try {
      j = JSON.parse(line);
    } catch {
      this.ctx.raw(line);
      return;
    }
    if (j.type !== 'stream_event') this.ctx.raw(line);
    // don't show subagent (Task) events, only the top level
    if (j.parent_tool_use_id) return;
    switch (j.type) {
      case 'system':
        if (j.subtype === 'init') {
          if (j.session_id) this.ctx.setAgentSessionId(j.session_id);
          this.model = j.model;
          this.apiKeySource = j.apiKeySource;
        }
        break;
      case 'rate_limit_event':
        this.onRateLimit(j.rate_limit_info);
        break;
      case 'stream_event':
        this.onStreamEvent(j.event ?? {});
        break;
      case 'assistant':
        if (j.message?.model) this.model = j.message.model;
        this.onAssistant(j);
        break;
      case 'user':
        this.onUser(j);
        break;
      case 'control_request':
        this.onControlRequest(j);
        break;
      case 'result':
        this.onResult(j);
        break;
    }
  }

  /** Subscription limits: remembered for the Harness page, the most utilized window goes into the result. */
  private onRateLimit(info: Json) {
    recordClaudeLimits(info, claudeProfile(this.ctx.session.agent.account).id);
    const windows = Object.entries((info?.unifiedWindows ?? {}) as Record<string, Json>);
    const top = windows.sort((a, b) => (b[1].utilization ?? 0) - (a[1].utilization ?? 0))[0];
    if (top && typeof top[1].utilization === 'number') this.limit = { window: top[0], utilization: top[1].utilization };
  }

  private onStreamEvent(e: Json) {
    switch (e.type) {
      case 'message_start':
        this.curMsgId = e.message?.id ?? `m${Date.now()}`;
        this.blockUid.clear();
        break;
      case 'content_block_start': {
        const t = e.content_block?.type;
        if (t === 'text' || t === 'thinking') {
          const uid = `${t === 'text' ? 't' : 'th'}:${this.curMsgId}:${e.index}`;
          this.blockUid.set(e.index, { uid, kind: t, text: '' });
          this.streamedMsgs.add(this.curMsgId);
          if (t === 'text') this.ctx.put(uid, { kind: 'text', text: '', streaming: true }, { persist: false });
        }
        break;
      }
      case 'content_block_delta': {
        const b = this.blockUid.get(e.index);
        if (!b) break;
        if (e.delta?.type === 'text_delta') {
          b.text += e.delta.text ?? '';
          this.ctx.patch(b.uid, { text: b.text } as any, { persist: false });
        } else if (e.delta?.type === 'thinking_delta') {
          b.text += e.delta.thinking ?? '';
        }
        break;
      }
      case 'content_block_stop': {
        const b = this.blockUid.get(e.index);
        if (!b) break;
        if (b.kind === 'text') this.ctx.put(b.uid, { kind: 'text', text: b.text, streaming: false });
        else if (b.text.trim()) this.ctx.put(b.uid, { kind: 'thinking', text: b.text });
        this.blockUid.delete(e.index);
        break;
      }
    }
  }

  private onAssistant(j: Json) {
    const msg = j.message ?? {};
    const blocks: Json[] = Array.isArray(msg.content) ? msg.content : [];
    blocks.forEach((b, i) => {
      if (b.type === 'tool_use') {
        const uid = `tool:${b.id}`;
        if (!this.ctx.get(uid)) this.ctx.put(uid, { kind: 'tool', toolId: b.id, name: b.name, input: b.input, status: 'running' });
      } else if (b.type === 'text' && !this.streamedMsgs.has(msg.id) && b.text) {
        this.ctx.put(`t:${msg.id}:a${i}`, { kind: 'text', text: b.text });
      } else if (b.type === 'thinking' && !this.streamedMsgs.has(msg.id) && b.thinking?.trim()) {
        this.ctx.put(`th:${msg.id}:a${i}`, { kind: 'thinking', text: b.thinking });
      }
    });
  }

  private onUser(j: Json) {
    const content = j.message?.content;
    if (!Array.isArray(content)) return;
    for (const c of content) {
      if (c.type !== 'tool_result') continue;
      const uid = `tool:${c.tool_use_id}`;
      if (!this.ctx.get(uid)) continue;
      const status = c.is_error ? (this.deniedTools.has(c.tool_use_id) ? 'denied' : 'error') : 'ok';
      this.ctx.patch(uid, { status, output: stringifyToolOutput(c.content) } as any);
    }
  }

  private onControlRequest(j: Json) {
    const req = j.request ?? {};
    if (req.subtype !== 'can_use_tool') {
      this.send({
        type: 'control_response',
        response: { subtype: 'error', request_id: j.request_id, error: `unsupported: ${req.subtype}` },
      });
      return;
    }
    this.pending.set(j.request_id, req);
    const questions: AskQuestion[] | undefined =
      req.tool_name === 'AskUserQuestion' && Array.isArray(req.input?.questions) ? req.input.questions : undefined;
    this.ctx.put(`ap:${j.request_id}`, {
      kind: 'approval',
      requestId: j.request_id,
      toolName: req.tool_name,
      input: req.input,
      status: 'pending',
      questions,
    });
    this.ctx.setStatus('waiting');
  }

  /** The turn's answer: the result goes to the feed, and the CLI's input ends (it exits when done). */
  private onResult(j: Json) {
    this.gotResult = true;
    if (j.session_id) this.ctx.setAgentSessionId(j.session_id);
    if (j.is_error && typeof j.result === 'string') this.ctx.put(`err:${j.uuid ?? Date.now()}`, { kind: 'notice', level: 'error', text: j.result });
    this.ctx.put(`res:${j.uuid ?? Date.now()}`, {
      kind: 'result',
      ok: !j.is_error,
      durationMs: j.duration_ms,
      billing: this.apiKeySource === 'none' ? 'subscription' : 'api',
      costUsd: j.total_cost_usd,
      limit: this.limit,
      model: this.model,
    });
    this.child.stdin.end();
  }

  /** Resolves once the process is gone (and its MCP config with it). */
  private lifecycle(): Promise<void> {
    return new Promise<void>((resolve) => {
      this.child.on('error', (err) => {
        this.ctx.put(`err:spawn:${Date.now()}`, {
          kind: 'notice',
          level: 'error',
          text: `Failed to start Claude Code (${CLAUDE_BIN}): ${err.message}`,
        });
        resolve();
      });
      this.child.on('close', (code) => {
        this.onExit(code);
        resolve();
      });
    }).finally(() => {
      if (this.mcp) rmSync(this.mcp.dir, { recursive: true, force: true });
    });
  }

  /** The process has exited: pending approvals expire; Stopped, or a crash unless it answered. */
  private onExit(code: number | null) {
    for (const id of this.pending.keys()) this.ctx.patch(`ap:${id}`, { status: 'expired' } as any);
    this.pending.clear();
    if (this.stopped) {
      this.ctx.put(`stop:${Date.now()}`, { kind: 'notice', level: 'info', text: stopNotice(this.stopReason) });
    } else if (!this.gotResult) {
      this.ctx.put(`err:exit:${Date.now()}`, { kind: 'notice', level: 'error', text: exitNotice('Claude Code', code, this.stderr.join('')) });
    }
  }

  private stop(reason: StopReason) {
    this.stopped = true;
    this.stopReason = reason;
    const pid = this.child.pid;
    try {
      if (pid) process.kill(-pid, 'SIGTERM');
    } catch {}
    setTimeout(() => {
      try {
        if (pid && this.child.exitCode === null) process.kill(-pid, 'SIGKILL');
      } catch {}
    }, 3000).unref();
  }

  private respond(requestId: string, d: ApprovalDecision): boolean {
    const req = this.pending.get(requestId);
    if (!req) return false;
    this.pending.delete(requestId);
    let response: Json;
    if (d.decision === 'allow') {
      const updatedInput = req.tool_name === 'AskUserQuestion' && d.answers ? { ...req.input, answers: d.answers } : req.input;
      response = { behavior: 'allow', updatedInput };
      // Plan approval: switch the CLI session out of plan mode, as the CLI itself suggests
      if (req.tool_name === 'ExitPlanMode' && Array.isArray(req.permission_suggestions)) response.updatedPermissions = req.permission_suggestions;
    } else {
      if (req.tool_use_id) this.deniedTools.add(req.tool_use_id);
      response = { behavior: 'deny', message: d.reason?.trim() || 'The user denied this action' };
    }
    this.send({ type: 'control_response', response: { subtype: 'success', request_id: requestId, response } });
    this.ctx.patch(`ap:${requestId}`, {
      status: d.decision === 'allow' ? 'allowed' : 'denied',
      answers: d.answers,
      reason: d.reason,
    } as any);
    if (this.pending.size === 0) this.ctx.setStatus('running');
    return true;
  }
}

export async function claudeVersion(): Promise<string | null> {
  const r = await exec(CLAUDE_BIN, ['--version'], { timeoutMs: 10_000 });
  return r.code === 0 ? r.out.trim() : null;
}
