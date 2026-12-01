import { spawn, spawnSync } from 'node:child_process';
import { statSync } from 'node:fs';
import { delimiter, join } from 'node:path';
import { childEnv } from './config.ts';

/**
 * One-shot child processes ("run and capture"), PATH lookup and shell quoting — the one
 * place for them (`proc.rs` in the Rust server). Children always get `childEnv()` (no hub
 * settings or secrets) plus `env`; stdin is closed unless `input` is given (some CLIs
 * otherwise wait for input and print nothing). Interactive and streaming processes (pty
 * jobs, agents, ripgrep) spawn on their own.
 */

export interface ExecOptions {
  /** Killed after this long (default 20 s). */
  timeoutMs?: number;
  /** Added on top of `childEnv()`. */
  env?: Record<string, string>;
  cwd?: string;
  /** Which streams to collect: the other one goes to /dev/null (default both). */
  capture?: 'out' | 'err' | 'both';
  /** Signal sent on timeout (default SIGTERM). */
  killSignal?: NodeJS.Signals;
  /** Written to stdin (closed after it). */
  input?: string;
}

export interface ExecResult {
  /** Exit code; null when the process failed to start or was killed (timeout, signal). */
  code: number | null;
  out: string;
  err: string;
  /** Why the process failed to start (ENOENT…). */
  error?: string;
  /** Killed after the timeout. */
  timedOut?: boolean;
}

const stdio = (capture: ExecOptions['capture'] = 'both', stdin: 'ignore' | 'pipe' = 'ignore') =>
  [stdin, capture === 'err' ? 'ignore' : 'pipe', capture === 'out' ? 'ignore' : 'pipe'] as const;

/** Run `cmd args…` (no shell) and collect its output. */
export function exec(cmd: string, args: string[], opts: ExecOptions = {}): Promise<ExecResult> {
  return new Promise((resolve) => {
    const p = spawn(cmd, args, { cwd: opts.cwd, stdio: [...stdio(opts.capture, opts.input === undefined ? 'ignore' : 'pipe')], env: { ...childEnv(), ...opts.env } });
    if (opts.input !== undefined) p.stdin?.on('error', () => {}).end(opts.input);
    // whole buffers decoded at the end: a chunk may end inside a UTF-8 character
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    const text = () => ({ out: Buffer.concat(out).toString('utf8'), err: Buffer.concat(err).toString('utf8') });
    let timedOut = false;
    const timer = setTimeout(() => ((timedOut = true), p.kill(opts.killSignal ?? 'SIGTERM')), opts.timeoutMs ?? 20_000);
    p.stdout?.on('data', (d: Buffer) => out.push(d));
    p.stderr?.on('data', (d: Buffer) => err.push(d));
    p.on('error', (e) => (clearTimeout(timer), resolve({ code: null, ...text(), error: e.message })));
    p.on('close', (code) => (clearTimeout(timer), resolve(timedOut ? { code: null, ...text(), timedOut } : { code, ...text() })));
  });
}

/** `exec` for the few places that can't wait (startup probes, exit hooks, rare static facts). */
export function execSync(cmd: string, args: string[], opts: ExecOptions = {}): ExecResult {
  const r = spawnSync(cmd, args, {
    cwd: opts.cwd,
    stdio: [...stdio(opts.capture, opts.input === undefined ? 'ignore' : 'pipe')],
    input: opts.input,
    encoding: 'utf8',
    timeout: opts.timeoutMs ?? 20_000,
    killSignal: opts.killSignal ?? 'SIGTERM',
    env: { ...childEnv(), ...opts.env },
  });
  const res: ExecResult = { code: r.status, out: r.stdout ?? '', err: r.stderr ?? '' };
  // a timeout also sets `error`, but the process did start (and `status` is null)
  if (r.error && !r.pid) res.error = r.error.message;
  else if (r.error) res.timedOut = true;
  return res;
}

/**
 * A lazy command wrapper of mise (Omarchy puts `~/.local/share/mise/command-wrappers` first on
 * PATH): running one makes mise download and install its own copy of the tool.
 */
export const isLazyWrapper = (path: string) => path.includes('/mise/command-wrappers/');

/** Whether `p` is a file (following symlinks). */
export const isFile = (p: string) => {
  try {
    return statSync(p).isFile();
  } catch {
    return false;
  }
};

/**
 * Where `bin` is on PATH: the first real file, else a lazy mise wrapper when that is all there
 * is (check with `isLazyWrapper` before running it for a mere status), else null.
 */
export function which(bin: string, path = process.env.PATH ?? ''): string | null {
  let wrapper: string | null = null;
  for (const dir of path.split(delimiter)) {
    if (!dir) continue;
    const p = join(dir, bin);
    if (!isFile(p)) continue;
    if (!isLazyWrapper(p)) return p;
    wrapper ??= p;
  }
  return wrapper;
}

/** A word for sh: plain words as they are, anything else in single quotes ('a'\''b'). */
export const shq = (s: string) => (/^[\w@%+=:,./-]+$/.test(s) ? s : shqAlways(s));

/** A word for sh, always in single quotes (text other code expects verbatim). */
export const shqAlways = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
