/**
 * The rest of the hub for agents (hub-tools.ts asks and dispatches): the agents and the hub's
 * settings, skills across the agents, the agents' own rules files, and projects and groups —
 * a new empty repository, a clone, a group and who is in it. Changes go through the same
 * approval card. The Rust server does the same in `hub_tools.rs`.
 */
import type { AgentKind, HubActionInfo, HubToolResult, PermissionMode, ProjectGroup } from '@hubness/shared';
import { groups } from './db/index.ts';
import { cloneRepo, createGroup, createRepo, groupProjects, listProjects, setDefaultInstructions, setDefaultPermission, setSessionInstructions, settings, updateGroup } from './catalog.ts';
import { AGENTS } from './agents/registry.ts';
import type { HubToolSpec } from './hub-tools-spec.ts';
import { HttpError } from './errors.ts';
import { extensionsOf, readRules, saveRules } from './extensions.ts';
import { agentsList } from './harness.ts';
import { skillConnect, skillContent, skillCreate, skillDisconnect, skillImport, skillImportPreview, skillsMatrix } from './skills.ts';

type Args = Record<string, unknown>;
type Ask = (info: HubActionInfo, run: (values: Record<string, string>) => Promise<string> | string) => Promise<HubToolResult>;

const str = (description: string) => ({ type: 'string', description });
const agentProp = { type: 'string', enum: AGENTS.map((a) => a.kind), description: `The agent: ${AGENTS.map((a) => `${a.kind} (${a.label})`).join(', ')}.` };
const agentsProp = { type: 'array', items: { type: 'string', enum: AGENTS.map((a) => a.kind) }, description: 'Which agents get it (default: every agent).' };

/** The tools of this module, after HUB_TOOLS in `tools/list` (names: ADMIN_TOOL_NAMES; the same text in hub_tools.rs). */
export const ADMIN_TOOLS: HubToolSpec[] = [
  {
    name: 'hub_agents',
    description: "The agents the hub runs (installed or not, version, signed in) and the hub's settings: the permission mode new sessions start with, the instructions every session gets, the instructions new projects start with.",
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'hub_settings_update',
    description: "Change the hub's settings: the permission mode new sessions start with (ask, acceptEdits, bypass, plan), the instructions every agent session gets, or the instructions new projects start with. Asks the person first.",
    inputSchema: {
      type: 'object',
      properties: {
        defaultPermission: { type: 'string', enum: ['ask', 'acceptEdits', 'bypass', 'plan'], description: 'Permission mode of new sessions.' },
        sessionInstructions: str('Instructions every agent session gets (replace the old ones).'),
        defaultInstructions: str('Instructions every new project starts with (replace the old ones).'),
      },
    },
  },
  {
    name: 'hub_skills',
    description: 'Skills across the agents: each skill, what it does and which agents have it. With `skill`: its SKILL.md.',
    inputSchema: { type: 'object', properties: { skill: str('A skill name: show its SKILL.md.') } },
  },
  {
    name: 'hub_skill_create',
    description: "Write a new skill (a SKILL.md: name, a description of when to use it, and the instructions) into the agents' own skills folders. Asks the person first.",
    inputSchema: {
      type: 'object',
      properties: { name: str('Skill name: lowercase letters, digits and -.'), description: str('When the agent should use it.'), body: str('The instructions (markdown).'), agents: agentsProp },
      required: ['name', 'description', 'body'],
    },
  },
  {
    name: 'hub_skill_import',
    description: 'Import skills from a git repository (a GitHub URL, possibly of a folder): the hub clones it, finds the SKILL.md files and installs the chosen ones for the agents. Asks the person first.',
    inputSchema: {
      type: 'object',
      properties: { url: str('Repository or folder URL.'), skills: { type: 'array', items: { type: 'string' }, description: 'Which of the found skills (default: all).' }, agents: agentsProp },
      required: ['url'],
    },
  },
  {
    name: 'hub_skill_connect',
    description: 'Give a skill one agent has to another agent too (copied into its skills folder), or take it away from an agent. Asks the person first.',
    inputSchema: {
      type: 'object',
      properties: { skill: str('The skill name.'), agent: agentProp, remove: { type: 'boolean', description: 'Take it away from the agent instead.' } },
      required: ['skill', 'agent'],
    },
  },
  {
    name: 'hub_rules',
    description: "An agent's own rules files (CLAUDE.md, AGENTS.md… in its home folder, read in every session of that agent): which there are, and with `path` the content of one.",
    inputSchema: { type: 'object', properties: { agent: agentProp, path: str('A path from the list: show its content.') }, required: ['agent'] },
  },
  {
    name: 'hub_rules_write',
    description: "Replace the content of one of an agent's own rules files (a path hub_rules lists). Asks the person first.",
    inputSchema: { type: 'object', properties: { agent: agentProp, path: str('The rules file, as hub_rules lists it.'), content: str('The whole new content.') }, required: ['agent', 'path', 'content'] },
  },
  {
    name: 'hub_project_create',
    description: "Create a new empty project (a folder with git init) in the hub's projects folder, or in a group's. Asks the person first.",
    inputSchema: { type: 'object', properties: { name: str('Folder / project name.'), group: str('Add it to this group (name or id).') }, required: ['name'] },
  },
  {
    name: 'hub_project_clone',
    description:
      'Clone a repository as a new project. Asks the person first; the clone runs as a terminal job and the project appears when it finishes (hub_projects shows it). A private https repository uses the git login of its host (System → Git access).',
    inputSchema: { type: 'object', properties: { url: str('https://, ssh:// or git@host:path URL.'), name: str('Folder name (default: from the URL).'), group: str('Add it to this group (name or id).') }, required: ['url'] },
  },
  {
    name: 'hub_group_create',
    description: 'Create a group of projects (one product of several repositories): a group session sees all of them. Asks the person first.',
    inputSchema: {
      type: 'object',
      properties: { name: str('Group name.'), description: str('What the product is.'), projects: { type: 'array', items: { type: 'string' }, description: 'Projects in it (names or ids).' } },
      required: ['name'],
    },
  },
  {
    name: 'hub_group_members',
    description: 'Add projects to a group or take them out. Asks the person first.',
    inputSchema: {
      type: 'object',
      properties: {
        group: str('The group: name or id.'),
        add: { type: 'array', items: { type: 'string' }, description: 'Projects to add (names or ids).' },
        remove: { type: 'array', items: { type: 'string' }, description: 'Projects to take out (names or ids).' },
      },
      required: ['group'],
    },
  },
];


const s = (v: unknown) => (typeof v === 'string' ? v.trim() : '');
const list = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x.trim() !== '').map((x) => x.trim()) : []);
const oneLine = (t: string) => t.replace(/\s*\n\s*/g, ' ').trim();
const short = (t: string, n = 300) => {
  const one = oneLine(t);
  return Array.from(one).length > n ? `${Array.from(one).slice(0, n).join('')}…` : one || '(empty)';
};

function pick<T extends { id: string; name: string }>(items: T[], ref: string, what: string): T {
  const exact = items.find((x) => x.id === ref) ?? items.find((x) => x.name === ref);
  if (exact) return exact;
  const loose = items.filter((x) => x.name.toLowerCase() === ref.toLowerCase());
  if (loose.length === 1) return loose[0]!;
  throw new HttpError(404, loose.length ? `Several ${what}s are called ${ref}: use the id` : `No ${what} ${ref}. There are: ${items.map((x) => x.name).join(', ') || 'none'}`);
}

const agentOf = (v: unknown): AgentKind => {
  const k = s(v);
  const a = AGENTS.find((x) => x.kind === k);
  if (!a) throw new HttpError(400, `agent: one of ${AGENTS.map((x) => x.kind).join(', ')}`);
  return a.kind as AgentKind;
};
const agentsOf = (v: unknown): AgentKind[] => {
  const given = list(v);
  return given.length ? given.map(agentOf) : (AGENTS.map((a) => a.kind) as AgentKind[]);
};

export async function adminDispatch(tool: string, a: Args, ask: Ask): Promise<HubToolResult | null> {
  switch (tool) {
    case 'hub_agents': {
      const r = await agentsList();
      const st = settings();
      const out = ['# Agents'];
      for (const x of r.agents) out.push(`- ${x.kind} (${x.label}) — ${x.available ? `installed ${x.version ?? x.detail}` : `not available: ${x.detail}`}${x.signedIn === false ? ', not signed in' : ''}`);
      out.push('', '# Hub settings', `- new sessions start in: ${st.defaultPermission}`, `- instructions for every session: ${short(st.sessionInstructions)}`, `- instructions new projects start with: ${short(st.defaultInstructions)}`);
      return { text: out.join('\n') };
    }
    case 'hub_settings_update': {
      const mode = s(a.defaultPermission);
      const lines: string[] = [];
      if (mode) lines.push(`new sessions start in: ${mode}`);
      if (typeof a.sessionInstructions === 'string') lines.push(`instructions for every session: ${short(a.sessionInstructions)}`);
      if (typeof a.defaultInstructions === 'string') lines.push(`instructions new projects start with: ${short(a.defaultInstructions)}`);
      if (!lines.length) return { text: 'Nothing to change: give defaultPermission, sessionInstructions or defaultInstructions.', isError: true };
      if (mode && !['ask', 'acceptEdits', 'bypass', 'plan'].includes(mode)) return { text: 'defaultPermission: ask, acceptEdits, bypass or plan', isError: true };
      return ask({ action: 'settings.update', title: "Change the hub's settings", lines }, () => {
        if (mode) setDefaultPermission(mode as PermissionMode);
        if (typeof a.sessionInstructions === 'string') setSessionInstructions(a.sessionInstructions);
        if (typeof a.defaultInstructions === 'string') setDefaultInstructions(a.defaultInstructions);
        return "The hub's settings are changed: new sessions get them.";
      });
    }
    case 'hub_skills': {
      if (s(a.skill)) {
        const c = skillContent(s(a.skill), undefined, null);
        return { text: c.content };
      }
      const m = skillsMatrix(null);
      if (!m.skills.length) return { text: 'No skills yet (hub_skill_create writes one, hub_skill_import brings them from a repository).' };
      return {
        text: [
          '# Skills',
          ...m.skills.map((k) => {
            const has = Object.entries(k.agents).filter(([, scope]) => scope).map(([kind, scope]) => (scope === 'user' ? kind : `${kind} (${scope})`));
            return `- ${k.name} — ${short(k.description, 200)} — ${has.join(', ') || 'no agent'}`;
          }),
        ].join('\n'),
      };
    }
    case 'hub_skill_create': {
      const name = s(a.name);
      const agents = agentsOf(a.agents);
      const body = typeof a.body === 'string' ? a.body : '';
      return ask({ action: 'skill.create', title: `Write the skill ${name}`, lines: [short(s(a.description), 300), `for: ${agents.join(', ')}`, `${body.split('\n').length} lines of instructions`] }, () => {
        skillCreate({ name, description: s(a.description), body, agents }, null);
        return `Wrote the skill ${name} for ${agents.join(', ')}: new sessions of those agents have it.`;
      });
    }
    case 'hub_skill_import': {
      const preview = await skillImportPreview(s(a.url));
      const wanted = list(a.skills);
      const chosen = wanted.length ? preview.skills.filter((k) => wanted.includes(k.name)) : preview.skills;
      if (!chosen.length) return { text: `No skills to import there${wanted.length ? ` named ${wanted.join(', ')}` : ''}. Found: ${preview.skills.map((k) => k.name).join(', ') || 'none'}`, isError: true };
      const agents = agentsOf(a.agents);
      const lines = [preview.url, ...chosen.map((k) => `${k.name} — ${short(k.description, 160)}`), `for: ${agents.join(', ')}`];
      return ask({ action: 'skill.import', title: `Import ${chosen.length} skill(s)`, lines }, () => {
        skillImport({ id: preview.id, skills: chosen.map((k) => k.name), agents }, null);
        return `Imported ${chosen.map((k) => k.name).join(', ')} for ${agents.join(', ')}.`;
      });
    }
    case 'hub_skill_connect': {
      const name = s(a.skill);
      const kind = agentOf(a.agent);
      const remove = a.remove === true;
      return ask({ action: remove ? 'skill.disconnect' : 'skill.connect', title: remove ? `Take the skill ${name} away from ${kind}` : `Give the skill ${name} to ${kind}`, lines: [] }, () => {
        if (remove) skillDisconnect(name, kind, null);
        else skillConnect(name, kind, null);
        return remove ? `${kind} no longer has ${name}.` : `${kind} has ${name} now.`;
      });
    }
    case 'hub_rules': {
      const kind = agentOf(a.agent);
      if (s(a.path)) {
        const r = readRules(kind, null, s(a.path));
        return { text: r.exists ? r.content : `${r.path} does not exist yet.` };
      }
      const rules = extensionsOf(kind, null).rules;
      return { text: rules.length ? [`# Rules files of ${kind}`, ...rules.map((r) => `- ${r.path} — ${r.label}${r.exists ? ` (${r.size} bytes)` : ' (not created yet)'}`)].join('\n') : `${kind} has no rules files the hub knows.` };
    }
    case 'hub_rules_write': {
      const kind = agentOf(a.agent);
      const path = s(a.path);
      const content = typeof a.content === 'string' ? a.content : '';
      const now = readRules(kind, null, path);
      const lines = [path, now.exists ? `${now.content.split('\n').length} lines → ${content.split('\n').length} lines` : `new file, ${content.split('\n').length} lines`];
      return ask({ action: 'rules.write', title: `Rewrite the rules file of ${kind}`, lines }, () => {
        saveRules(kind, null, path, content);
        return `Wrote ${path}: new ${kind} sessions read it.`;
      });
    }
    case 'hub_project_create': {
      const name = s(a.name);
      const group = s(a.group) ? pick(groups.list(), s(a.group), 'group') : null;
      return ask({ action: 'project.create', title: `Create the project ${name}`, lines: group ? [`in the group ${group.name}`] : [] }, async () => {
        const p = await createRepo({ name, groupId: group?.id });
        return `Created the project ${p.name} (${p.path}).`;
      });
    }
    case 'hub_project_clone': {
      const url = s(a.url);
      const group = s(a.group) ? pick(groups.list(), s(a.group), 'group') : null;
      const lines = [url, ...(s(a.name) ? [`folder: ${s(a.name)}`] : []), ...(group ? [`in the group ${group.name}`] : [])];
      return ask({ action: 'project.clone', title: 'Clone a repository as a new project', lines }, () => {
        const job = cloneRepo({ url, name: s(a.name) || undefined, groupId: group?.id });
        return `Cloning (${job.title}): the project appears when it finishes — hub_projects shows it.`;
      });
    }
    case 'hub_group_create': {
      const name = s(a.name);
      const members = list(a.projects).map((p) => pick(listProjects(), p, 'project'));
      const lines = [...(s(a.description) ? [short(s(a.description))] : []), ...(members.length ? [`projects: ${members.map((p) => p.name).join(', ')}`] : [])];
      return ask({ action: 'group.create', title: `Create the group ${name}`, lines }, () => {
        const g = createGroup({ name, description: s(a.description), projectIds: members.map((p) => p.id) });
        return `Created the group ${g.name}.`;
      });
    }
    case 'hub_group_members': {
      const g: ProjectGroup = pick(groups.list(), s(a.group), 'group');
      const add = list(a.add).map((p) => pick(listProjects(), p, 'project'));
      const remove = list(a.remove).map((p) => pick(listProjects(), p, 'project'));
      if (!add.length && !remove.length) return { text: 'Nothing to change: give add or remove.', isError: true };
      const lines = [...(add.length ? [`add: ${add.map((p) => p.name).join(', ')}`] : []), ...(remove.length ? [`take out: ${remove.map((p) => p.name).join(', ')}`] : [])];
      return ask({ action: 'group.members', title: `Change who is in the group ${g.name}`, lines }, () => {
        const now = groups.get(g.id) ?? g;
        const ids = [...new Set([...now.projectIds, ...add.map((p) => p.id)])].filter((id) => !remove.some((p) => p.id === id));
        const r = updateGroup(g.id, { name: now.name, projectIds: ids });
        return `The group ${r.name} has ${groupProjects(groups.get(g.id) ?? r).map((p) => p.name).join(', ') || 'no projects'} now.`;
      });
    }
    default:
      return null;
  }
}
