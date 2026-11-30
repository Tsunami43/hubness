import './setup.ts';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ADMIN_TOOL_NAMES, hubToolNames } from '../src/hub-tools-spec.ts';
import { ADMIN_TOOLS } from '../src/hub-tools-admin.ts';
import { hubTools } from '../src/hub-tools.ts';

test('hub tools: the names the agents pre-allow are the tools the hub lists', () => {
  assert.deepEqual(ADMIN_TOOLS.map((t) => t.name), ADMIN_TOOL_NAMES);
  assert.deepEqual(hubToolNames('hub'), hubTools().map((t) => `mcp__hub__${t.name}`));
  for (const t of hubTools()) {
    assert.match(t.name, /^hub_[a-z_]+$/);
    assert.ok(t.description.length > 30, t.name);
    assert.equal(t.inputSchema.type, 'object');
  }
});
