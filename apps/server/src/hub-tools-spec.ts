/**
 * The hub MCP's `hub_*` tools as `tools/list` gives them (hub-tools.ts does the work). No
 * imports: the agent adapters read the names (they need no permission prompt of the agent —
 * a change asks in the hub's own card).
 */
export interface HubToolSpec {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
}

const str = (description: string) => ({ type: 'string', description });
const target = {
  project: str('Project: its name or id. Default: the project of this session.'),
  group: str('Group: its name or id (instead of a project).'),
};

/** The tools, as `tools/list` gives them (the same text in hub_tools.rs). */
export const HUB_TOOLS: HubToolSpec[] = [
  {
    name: 'hub_context',
    description:
      "What the hub has for a project or group (default: this session's): its SSH connections with what each server is (prod / dev), git logins per host, secrets' names, run commands, and the SSH connections not attached yet. Read it before working on servers, deploying or looking at logs.",
    inputSchema: { type: 'object', properties: target },
  },
  {
    name: 'hub_projects',
    description: "The hub's projects (name, id, folder, remote) and groups with their projects.",
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'hub_ssh_connections',
    description: "Every SSH connection the hub holds (System → SSH): name, user@host:port, what the server is, tested or not. The keys stay in the hub.",
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'hub_ssh_bind',
    description:
      'Attach an SSH connection to a project or group, with a note on what it is for there (agents read it: "production — read logs only"). Asks the person first. Agent sessions there reach it as `ssh <name>` once it is tested.',
    inputSchema: {
      type: 'object',
      properties: { connection: str('The connection: its name or id.'), note: str('What it is for in this project.'), ...target },
      required: ['connection'],
    },
  },
  {
    name: 'hub_ssh_unbind',
    description: 'Detach an SSH connection from a project or group. Asks the person first.',
    inputSchema: { type: 'object', properties: { connection: str('The connection: its name or id.'), ...target }, required: ['connection'] },
  },
  {
    name: 'hub_ssh_create',
    description:
      "Add an SSH connection to the hub: the hub generates its key and gives back the public key and the command that puts it into the server's authorized_keys (the person runs it on the server). Then hub_ssh_test, then hub_ssh_bind. Asks the person first.",
    inputSchema: {
      type: 'object',
      properties: {
        name: str('Short alias, used as `ssh <name>` (letters, digits, . _ -).'),
        host: str('Host name or IP address.'),
        port: { type: 'number', description: 'SSH port (22 when left out).' },
        username: str('User on the server.'),
        description: str('What the server is: "production API, Ubuntu, docker compose in /srv/api".'),
      },
      required: ['name', 'host', 'username'],
    },
  },
  {
    name: 'hub_ssh_test',
    description: "Connect to an SSH connection once and trust the server's host key (agents get only tested connections). Asks the person first.",
    inputSchema: { type: 'object', properties: { connection: str('The connection: its name or id.') }, required: ['connection'] },
  },
  {
    name: 'hub_project_update',
    description: "Change a project's name, description (what it is) or instructions (how agents should work in it). Asks the person first.",
    inputSchema: {
      type: 'object',
      properties: { project: target.project, name: str('New name.'), description: str('New description.'), instructions: str('New instructions (replace the old ones).') },
    },
  },
  {
    name: 'hub_group_update',
    description: "Change a group's name, description or instructions. Asks the person first.",
    inputSchema: {
      type: 'object',
      properties: { group: str('The group: its name or id.'), name: str('New name.'), description: str('New description.'), instructions: str('New instructions.') },
      required: ['group'],
    },
  },
  {
    name: 'hub_run_add',
    description: 'Add a named run command to a project (Run panel): e.g. "dev" → "pnpm dev" with port 5173 for the preview. Asks the person first.',
    inputSchema: {
      type: 'object',
      properties: {
        project: target.project,
        name: str('Name of the command.'),
        command: str('Shell command.'),
        port: { type: 'number', description: 'The app port for the preview (detected from the output when left out).' },
      },
      required: ['name', 'command'],
    },
  },
  {
    name: 'hub_mcp_catalog',
    description:
      'Search the MCP catalog (the hub\'s popular list, or the MCP Registry with a query): servers like Grafana, GitHub, Postgres, with how each runs and the values it needs (token, URL). Then hub_mcp_add with its id.',
    inputSchema: { type: 'object', properties: { query: str('What to look for: "grafana", "postgres". Empty — the popular list.') } },
  },
  {
    name: 'hub_mcp_servers',
    description: 'The MCP servers the hub keeps for projects and groups: what each reaches and where it is attached. (Servers every agent has everywhere are in Harness → MCP.)',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'hub_mcp_add',
    description:
      "Add an MCP server to the hub and attach it to a project or group (default: this session's) — from the catalog (catalog: its id) or by hand (command / url). Values it needs (tokens, URLs) are asked from the person on the approval card; pass in env / headers only values the person gave you in this chat. Its tools reach agent sessions there from their next message.",
    inputSchema: {
      type: 'object',
      properties: {
        catalog: str('Catalog id from hub_mcp_catalog (e.g. io.github.grafana/mcp-grafana).'),
        option: { type: 'number', description: 'Which of the catalog entry\'s ways to run it (index from hub_mcp_catalog; default the first).' },
        name: str('Short name its tools appear under (letters, digits, - _). Default: the catalog\'s.'),
        transport: { type: 'string', enum: ['stdio', 'http', 'sse'], description: 'By hand: stdio (a command) or http / sse (a URL).' },
        command: str('By hand, stdio: the command.'),
        args: { type: 'array', items: { type: 'string' }, description: 'By hand, stdio: its arguments.' },
        url: str('By hand, http / sse: the address.'),
        env: { type: 'object', additionalProperties: { type: 'string' }, description: 'Variables the person gave in the chat (others are asked on the card).' },
        headers: { type: 'object', additionalProperties: { type: 'string' }, description: 'Headers the person gave in the chat.' },
        ask: { type: 'array', items: { type: 'string' }, description: 'By hand: names of the values to ask the person for on the card — variables of a command, headers (X-API-Key, Authorization) of an http / sse server.' },
        description: str('What it is and what it reaches: "Grafana of production: metrics, Loki logs of the API". Agents read it.'),
        note: str('What it is for in this project.'),
        ...target,
      },
    },
  },
  {
    name: 'hub_mcp_bind',
    description: 'Attach an MCP server the hub keeps to a project or group, with a note on what it is for there. Asks the person first.',
    inputSchema: { type: 'object', properties: { server: str('The server: its name or id.'), note: str('What it is for here.'), ...target }, required: ['server'] },
  },
  {
    name: 'hub_mcp_unbind',
    description: 'Detach an MCP server from a project or group. Asks the person first.',
    inputSchema: { type: 'object', properties: { server: str('The server: its name or id.'), ...target }, required: ['server'] },
  },
  {
    name: 'hub_mcp_set',
    description: "Change an MCP server's values (a new token) or description: values are asked from the person on the card unless the person gave them in this chat. Asks the person first.",
    inputSchema: {
      type: 'object',
      properties: {
        server: str('The server: its name or id.'),
        ask: { type: 'array', items: { type: 'string' }, description: 'Names of the values to ask the person for: variables of a command, headers of an http / sse server.' },
        env: { type: 'object', additionalProperties: { type: 'string' }, description: 'Variables the person gave in the chat.' },
        headers: { type: 'object', additionalProperties: { type: 'string' }, description: 'Headers the person gave in the chat (http / sse servers).' },
        description: str('New description.'),
      },
      required: ['server'],
    },
  },
  {
    name: 'hub_mcp_remove',
    description: 'Remove an MCP server from the hub (from every project it is attached to). Asks the person first.',
    inputSchema: { type: 'object', properties: { server: str('The server: its name or id.') }, required: ['server'] },
  },
];

/** The names of the rest of the hub's tools (hub-tools-admin.ts lists and does them). */
export const ADMIN_TOOL_NAMES = [
  'hub_agents',
  'hub_settings_update',
  'hub_skills',
  'hub_skill_create',
  'hub_skill_import',
  'hub_skill_connect',
  'hub_rules',
  'hub_rules_write',
  'hub_project_create',
  'hub_project_clone',
  'hub_group_create',
  'hub_group_members',
];

/** `mcp__hub__<tool>` names for the agents' allow lists. */
export const hubToolNames = (server: string) => [...HUB_TOOLS.map((t) => t.name), ...ADMIN_TOOL_NAMES].map((n) => `mcp__${server}__${n}`);
