/**
 * The rest of the hub for agents (hub-tools.ts asks and dispatches): the agents and the hub's
 * settings, skills across the agents, the agents' own rules files, and projects and groups —
 * a new empty repository, a clone, a group and who is in it. Changes go through the same
 * approval card. The Rust server does the same in `hub_tools.rs`.
 */
import { readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import type { AgentKind, HubActionDetail, HubActionInfo, HubToolResult, PermissionMode, ProjectGroup } from '@hubness/shared';
import { config } from './config.ts';
import { groups } from './db/index.ts';
import { cloneRepo, createGroup, createRepo, groupProjects, listProjects, setDefaultInstructions, setDefaultPermission, setSessionInstructions, settings, updateGroup } from './catalog.ts';
import { AGENTS } from './agents/registry.ts';
import type { HubToolSpec } from './hub-tools-spec.ts';
import { HttpError } from './errors.ts';
import { isCloneUrl } from './git-providers.ts';
import { MAX_CARD_TEXT, cutNote, lineDiff, maskUrl, oneLine, textLine, withDetails } from './hub-text.ts';
import type { AskOptions, Run } from './hub-tools.ts';
import { extensionsOf, readRules, saveRules } from './extensions.ts';
import { agentsList } from './harness.ts';
import { skillConnect, skillContent, skillCreate, skillDisconnect, skillImport, skillImportPreview, skillMarkdown, skillsMatrix } from './skills.ts';

type Args = Record<string, unknown>;
/** What hub-tools.ts gives this module: the approval card, and how many changes of a kind the session has waiting. */
interface Hub {
  ask: (info: HubActionInfo, run: Run, opts: AskOptions) => Promise<HubToolResult>;
  waiting: (action: string) => number;
}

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
/** One line for an answer the agent reads (a cut one ends with …). */
const short = (t: string, n = 300) => {
  const one = oneLine(t);
  return Array.from(one).length > n ? `${Array.from(one).slice(0, n).join('')}…` : one || '(empty)';
};
const bad = (message: string) => new HttpError(400, message);

const SKILL_NAME_RE = /^[A-Za-z0-9_-]{1,64}$/;
const INSTRUCTIONS_MAX = 20_000;
/** Imports of one session that may wait for an answer at once: each holds a clone of a repository. */
const MAX_IMPORTS_WAITING = 2;
/** The SKILL.md files an import card shows in full; the rest are named. */
const MAX_IMPORT_SHOWN = 10;

/** A text the card must show whole: one too long for it is refused, never approved unseen. */
function cardText(field: string, text: string): string {
  if (text.length > MAX_CARD_TEXT) throw bad(`${field}: at most ${MAX_CARD_TEXT} characters through this tool (the person can edit a longer one in the hub)`);
  return text;
}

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
  return given.length ? [...new Set(given.map(agentOf))] : (AGENTS.map((a) => a.kind) as AgentKind[]);
};

const importDir = (id: string) => join(config.dataDir, 'tmp', 'skill-imports', id);

/** The SKILL.md of a skill found in an import's clone (`path`: its folder in the repository), as the card shows it. */
function importedSkill(id: string, path: string): string {
  try {
    return readFileSync(join(importDir(id), 'repo', path, 'SKILL.md'), 'utf8');
  } catch {
    return '';
  }
}

export async function adminDispatch(tool: string, a: Args, hub: Hub): Promise<HubToolResult | null> {
  const ask = hub.ask;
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
      const session = typeof a.sessionInstructions === 'string' ? a.sessionInstructions : undefined;
      const fresh = typeof a.defaultInstructions === 'string' ? a.defaultInstructions : undefined;
      const lines: string[] = [];
      const details: HubActionDetail[] = [];
      if (mode) lines.push(`new sessions start in: ${mode}`);
      if (session !== undefined) lines.push(textLine('instructions for every session', session, details));
      if (fresh !== undefined) lines.push(textLine('instructions new projects start with', fresh, details));
      if (!lines.length) return { text: 'Nothing to change: give defaultPermission, sessionInstructions or defaultInstructions.', isError: true };
      // everything is checked before the person is asked: an allowed change is made whole, or not at all
      if (mode && !['ask', 'acceptEdits', 'bypass', 'plan'].includes(mode)) return { text: 'defaultPermission: ask, acceptEdits, bypass or plan', isError: true };
      if (session !== undefined && session.length > INSTRUCTIONS_MAX) throw bad(`sessionInstructions: at most ${INSTRUCTIONS_MAX} characters`);
      if (fresh !== undefined && fresh.length > INSTRUCTIONS_MAX) throw bad(`defaultInstructions: at most ${INSTRUCTIONS_MAX} characters`);
      // the permission mode of every new session, the instructions every session reads: asked each time
      return ask(
        { action: 'settings.update', title: "Change the hub's settings", lines, ...withDetails(details), once: true },
        () => {
          if (mode) setDefaultPermission(mode as PermissionMode);
          if (session !== undefined) setSessionInstructions(session);
          if (fresh !== undefined) setDefaultInstructions(fresh);
          return "The hub's settings are changed: new sessions get them.";
        },
        { target: '' },
      );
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
      if (!SKILL_NAME_RE.test(name)) throw bad('name: letters, digits, - and _ only (at most 64)');
      const description = s(a.description);
      if (!description) throw bad('description: say when the agent should use the skill');
      if (Array.from(description).length > 1024) throw bad('description: at most 1024 characters');
      const agents = agentsOf(a.agents);
      const body = cardText('body', typeof a.body === 'string' ? a.body : '');
      // the file as it is written, whole: every session of those agents may read it
      const details: HubActionDetail[] = [{ label: `${name}/SKILL.md`, text: skillMarkdown(name, description, body) }];
      return ask(
        { action: 'skill.create', title: `Write the skill ${name}`, lines: [cutNote(description), `for: ${agents.join(', ')}`, `${body.split('\n').length} lines of instructions`], details, once: true },
        () => {
          skillCreate({ name, description, body, agents }, null);
          return `Wrote the skill ${name} for ${agents.join(', ')}: new sessions of those agents have it.`;
        },
        { target: name },
      );
    }
    case 'hub_skill_import': {
      const agents = agentsOf(a.agents);
      // each import waiting for an answer holds a clone: a session may keep only a few
      if (hub.waiting('skill.import') >= MAX_IMPORTS_WAITING) throw new HttpError(429, 'Earlier skill imports of this session still wait for the person: they are answered first.');
      const preview = await skillImportPreview(s(a.url));
      const drop = () => rmSync(importDir(preview.id), { recursive: true, force: true });
      const wanted = list(a.skills);
      const chosen = wanted.length ? preview.skills.filter((k) => wanted.includes(k.name)) : preview.skills;
      if (!chosen.length) {
        drop();
        return { text: `No skills to import there${wanted.length ? ` named ${wanted.join(', ')}` : ''}. Found: ${preview.skills.map((k) => k.name).join(', ') || 'none'}`, isError: true };
      }
      const lines = [maskUrl(preview.url), ...chosen.map((k) => `${k.name} — ${cutNote(k.description, 160)}`), `for: ${agents.join(', ')}`];
      // what the agents will read, whole (the first skills; the rest are named, and can be imported by name to be read)
      const details: HubActionDetail[] = chosen.slice(0, MAX_IMPORT_SHOWN).map((k) => {
        const text = importedSkill(preview.id, k.path);
        const cut = text.length > MAX_CARD_TEXT;
        return { label: `${k.name}/SKILL.md${cut ? ` (${MAX_CARD_TEXT} of ${text.length} characters)` : ''}`, text: cut ? text.slice(0, MAX_CARD_TEXT) : text };
      });
      if (chosen.length > MAX_IMPORT_SHOWN) lines.push(`SKILL.md of the first ${MAX_IMPORT_SHOWN} is below; ${chosen.length - MAX_IMPORT_SHOWN} more are not shown`);
      return ask(
        { action: 'skill.import', title: `Import ${chosen.length} skill(s)`, lines, details, once: true },
        () => {
          skillImport({ id: preview.id, skills: chosen.map((k) => k.name), agents }, null);
          return `Imported ${chosen.map((k) => k.name).join(', ')} for ${agents.join(', ')}.`;
        },
        { target: preview.url, drop },
      );
    }
    case 'hub_skill_connect': {
      const name = s(a.skill);
      if (!SKILL_NAME_RE.test(name)) throw bad('name: letters, digits, - and _ only (at most 64)');
      const kind = agentOf(a.agent);
      const remove = a.remove === true;
      const row = skillsMatrix(null).skills.find((k) => k.name === name);
      if (!row) throw new HttpError(404, 'Skill not found');
      if (remove && !row.agents[kind]) throw new HttpError(404, 'This agent does not have the skill');
      return ask(
        { action: remove ? 'skill.disconnect' : 'skill.connect', title: remove ? `Take the skill ${name} away from ${kind}` : `Give the skill ${name} to ${kind}`, lines: [] },
        () => {
          if (remove) skillDisconnect(name, kind, null);
          else skillConnect(name, kind, null);
          return remove ? `${kind} no longer has ${name}.` : `${kind} has ${name} now.`;
        },
        { target: `${kind} ${name}` },
      );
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
      const content = cardText('content', typeof a.content === 'string' ? a.content : '');
      const now = readRules(kind, null, path);
      if (now.exists && now.content === content) return { text: `${path} already has this content: nothing to change.` };
      const lines = [path, now.exists ? `${now.content.split('\n').length} lines → ${content.split('\n').length} lines` : `new file, ${content.split('\n').length} lines`];
      // what changes in the file, line by line (a new file: all of it): every session of that agent reads it
      const diff = now.exists ? lineDiff(now.content, content) : '';
      const details: HubActionDetail[] = [diff ? { label: 'Changes', text: diff, diff: true } : { label: now.exists ? 'New content' : 'Content', text: content }];
      return ask(
        { action: 'rules.write', title: `Rewrite the rules file of ${kind}`, lines, details, once: true },
        () => {
          saveRules(kind, null, path, content);
          return `Wrote ${path}: new ${kind} sessions read it.`;
        },
        { target: path },
      );
    }
    case 'hub_project_create': {
      const name = s(a.name);
      if (!name.replace(/[^\w.-]+/g, '-').replace(/^[-.]+|-+$/g, '')) throw bad('Name is required');
      const group = s(a.group) ? pick(groups.list(), s(a.group), 'group') : null;
      return ask(
        { action: 'project.create', title: `Create the project ${cutNote(name, 120)}`, lines: group ? [`in the group ${group.name}`] : [] },
        async () => {
          const p = await createRepo({ name, groupId: group?.id });
          return `Created the project ${p.name} (${p.path}).`;
        },
        { target: `${group?.id ?? '-'} ${name}` },
      );
    }
    case 'hub_project_clone': {
      const url = s(a.url);
      if (!isCloneUrl(url)) throw bad('Use an https://, ssh:// or git@host:path repository URL');
      const group = s(a.group) ? pick(groups.list(), s(a.group), 'group') : null;
      const lines = [maskUrl(url), ...(s(a.name) ? [`folder: ${cutNote(s(a.name), 120)}`] : []), ...(group ? [`in the group ${group.name}`] : [])];
      return ask(
        { action: 'project.clone', title: 'Clone a repository as a new project', lines },
        () => {
          const job = cloneRepo({ url, name: s(a.name) || undefined, groupId: group?.id });
          return `Cloning (${job.title}): the project appears when it finishes — hub_projects shows it.`;
        },
        { target: `${group?.id ?? '-'} ${s(a.name)} ${url}` },
      );
    }
    case 'hub_group_create': {
      const name = s(a.name);
      if (!name) throw bad('Name is required');
      if (name.length > 120) throw bad('name is too long (max 120)');
      const description = s(a.description);
      if (description.length > 4000) throw bad('description is too long (max 4000)');
      const members = list(a.projects).map((p) => pick(listProjects(), p, 'project'));
      const details: HubActionDetail[] = [];
      const lines = [...(description ? [textLine('Description', description, details)] : []), ...(members.length ? [`projects: ${members.map((p) => p.name).join(', ')}`] : [])];
      return ask(
        { action: 'group.create', title: `Create the group ${name}`, lines, ...withDetails(details) },
        () => {
          const g = createGroup({ name, description, projectIds: members.map((p) => p.id) });
          return `Created the group ${g.name}.`;
        },
        { target: `${name} ${members.map((p) => p.id).sort().join(',')}` },
      );
    }
    case 'hub_group_members': {
      const g: ProjectGroup = pick(groups.list(), s(a.group), 'group');
      const add = list(a.add).map((p) => pick(listProjects(), p, 'project'));
      const remove = list(a.remove).map((p) => pick(listProjects(), p, 'project'));
      if (!add.length && !remove.length) return { text: 'Nothing to change: give add or remove.', isError: true };
      const lines = [...(add.length ? [`add: ${add.map((p) => p.name).join(', ')}`] : []), ...(remove.length ? [`take out: ${remove.map((p) => p.name).join(', ')}`] : [])];
      // a group session sees every project of the group: the very same projects only are remembered
      const ids = (ps: { id: string }[]) => ps.map((p) => p.id).sort().join(',');
      return ask(
        { action: 'group.members', title: `Change who is in the group ${g.name}`, lines },
        () => {
          const now = groups.get(g.id) ?? g;
          const ids = [...new Set([...now.projectIds, ...add.map((p) => p.id)])].filter((id) => !remove.some((p) => p.id === id));
          const r = updateGroup(g.id, { name: now.name, projectIds: ids });
          return `The group ${r.name} has ${groupProjects(groups.get(g.id) ?? r).map((p) => p.name).join(', ') || 'no projects'} now.`;
        },
        { target: `${g.id} +${ids(add)} -${ids(remove)}` },
      );
    }
    default:
      return null;
  }
}
