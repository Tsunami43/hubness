// `minisign -V -q -P <key> -m <file> -x <sig>` for install.sh tests, checked with node:crypto
import { readFileSync } from 'node:fs';
import { minisignVerify } from './minisign.ts';

const args = process.argv.slice(2);
const opt = (flag: string) => args[args.indexOf(flag) + 1] ?? '';
if (!args.includes('-V')) process.exit(2);
process.exit(minisignVerify(opt('-P'), readFileSync(opt('-m')), readFileSync(opt('-x'), 'utf8')) ? 0 : 1);
