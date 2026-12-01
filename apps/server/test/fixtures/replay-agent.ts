// A fake agent CLI for normalizer tests: replays recorded agent output (a fixture of
// stdout lines) so the real adapter parses it. REPLAY_MODE picks the protocol:
//  - stream: print the lines after the first message arrives, exit when stdin closes (Claude Code stream-json);
//    a `{"replay":"await"}` line pauses until the next stdin line (a control_response);
//    a `{"replay":"after-close"}` line keeps the process after stdin closes (Claude Code waiting
//    for its background tasks): the rest is printed then, `{"replay":"sleep","ms":N}` pauses;
//  - acp: JSON-RPC — for each client request emit the recorded messages up to the next
//    response (its id rewritten to the request's); agent requests wait for the client's answer;
//    a `{"replay":"stream"}` line then streams tool calls without end (an agent in the middle
//    of its work) until the process is killed.
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';

type Json = Record<string, any>;
const lines = readFileSync(process.env.REPLAY_FIXTURE!, 'utf8').split('\n').filter((l) => l.trim());
const out = (m: unknown) => process.stdout.write((typeof m === 'string' ? m : JSON.stringify(m)) + '\n');
const input = createInterface({ input: process.stdin });

if (process.env.REPLAY_MODE === 'stream') {
  const queue = [...lines];
  const flush = () => {
    while (queue.length) {
      // the rest waits for stdin to close
      if ((JSON.parse(queue[0]!) as Json).replay === 'after-close') return;
      const line = queue.shift()!;
      if ((JSON.parse(line) as Json).replay === 'await') return;
      out(line);
    }
  };
  input.on('line', flush);
  input.on('close', async () => {
    if (queue[0] && (JSON.parse(queue[0]) as Json).replay === 'after-close') {
      queue.shift();
      for (const line of queue) {
        const m = JSON.parse(line) as Json;
        if (m.replay === 'sleep') await new Promise((r) => setTimeout(r, m.ms));
        else out(line);
      }
    }
    process.exit(0);
  });
} else {
  const fixture = lines.map((l) => JSON.parse(l) as Json);
  let pos = 0;
  let waitingFor: number | null = null;
  let current: number | null = null;
  const pump = () => {
    while (pos < fixture.length && waitingFor === null && current !== null) {
      const m = fixture[pos++]!;
      if (m.replay === 'stream') {
        let n = 0;
        const next = () => {
          const id = `stream_${++n}`;
          const update = (u: Json) => out({ jsonrpc: '2.0', method: 'session/update', params: { update: { toolCallId: id, ...u } } });
          update({ sessionUpdate: 'tool_call', title: 'bash', kind: 'execute', status: 'pending', rawInput: { command: `echo ${n}` } });
          update({ sessionUpdate: 'tool_call_update', status: 'completed', content: [{ type: 'content', content: { type: 'text', text: String(n) } }] });
          setImmediate(next);
        };
        next();
        return;
      }
      if (m.method && m.id !== undefined) {
        out(m);
        waitingFor = m.id;
      } else if (m.method) out(m);
      else {
        out({ ...m, id: current });
        current = null;
      }
    }
  };
  input.on('line', (l) => {
    const m = JSON.parse(l) as Json;
    if (m.method && m.id !== undefined) {
      current = m.id;
      pump();
    } else if (!m.method && m.id === waitingFor) {
      waitingFor = null;
      pump();
    }
  });
  input.on('close', () => process.exit(0));
}
