import { exec, which } from '../proc.ts';

/** Running official CLIs for System pages (C locale, no colors, with a timeout). */

export interface CmdResult {
  code: number;
  out: string;
  err: string;
}

/** A missing binary is code 127, a killed or timed-out process code 1 (with the output read so far). */
export async function sh(cmd: string, args: string[], timeoutMs = 20_000): Promise<CmdResult> {
  const r = await exec(cmd, args, { timeoutMs, env: { LC_ALL: 'C', SYSTEMD_COLORS: '0' } });
  return r.error !== undefined ? { code: 127, out: r.out, err: r.error } : { code: r.code ?? 1, out: r.out, err: r.err };
}

export const onPath = (bin: string) => which(bin) !== null;
