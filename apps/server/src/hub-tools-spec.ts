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
];

/** `mcp__hub__<tool>` names for the agents' allow lists. */
export const hubToolNames = (server: string) => HUB_TOOLS.map((t) => `mcp__${server}__${t.name}`);
