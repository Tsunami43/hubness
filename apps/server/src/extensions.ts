import { closeSync, cpSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, readSync, realpathSync, renameSync, rmSync, statSync } from 'node:fs';
import { basename, dirname, join, sep } from 'node:path';
import type {
  CommandInfo,
  ExtensionCreateInput,
  ExtensionTargets,
  HarnessExtensions,
  HarnessExtensionsAll,
  RulesFileContent,
  RulesFileInfo,
  SkillInfo,
  SubagentInfo,
} from '@hubness/shared';
import { AGENTS, agentOr404 } from './agents/registry.ts';
import { writeConfig } from './agents/mcp-config.ts';
import type { ExtensionDir, ExtensionLayout } from './agents/types.ts';
import { config } from './config.ts';
import { projects } from './db/index.ts';
import { HttpError } from './errors.ts';

/**
 * What an agent is extended with (Harness page): skills, rules files, subagents, commands
 * and plugins, read from the folders each agent module names. The rules files the listing
 * names can be opened and saved; subagents and commands can be created in the agents' user
 * or project folders, and their markdown files edited or moved into the hub trash.
 */

const HEAD_BYTES = 64 * 1024;
const MAX_ENTRIES = 500;
const MAX_RULES = 1024 * 1024;

/** The first `max` bytes of a file as text ('' when unreadable). */
export function readHead(path: string, max = HEAD_BYTES): string {
  let fd: number | null = null;
  try {
    fd = openSync(path, 'r');
    const buf = Buffer.alloc(max);
    const n = readSync(fd, buf, 0, max, 0);
    return buf.subarray(0, n).toString('utf8');
  } catch {
    return '';
  } finally {
    if (fd !== null) closeSync(fd);
  }
}

const cut = (s: string, n: number) => Array.from(s).slice(0, n).join('');

function unquote(v: string): string {
  if (v.length >= 2 && v.startsWith('"') && v.endsWith('"')) {
    try {
      return JSON.parse(v);
    } catch {
      return v.slice(1, -1);
    }
  }
  if (v.length >= 2 && v.startsWith("'") && v.endsWith("'")) return v.slice(1, -1).replace(/''/g, "'");
  return v;
}

/**
 * YAML frontmatter, the small subset agents use: top-level `key: value` with plain or quoted
 * values, plain values continued on indented lines, and `>` / `|` block scalars. Nested
 * maps and lists are skipped. Never throws.
 */
export function parseFrontmatter(text: string): { fields: Record<string, string>; body: string } {
  const lines = text.replace(/^﻿/, '').split('\n').map((l) => l.replace(/\r$/, ''));
  if (lines[0]?.trim() !== '---') return { fields: {}, body: text };
  const end = lines.findIndex((l, i) => i > 0 && (l.trim() === '---' || l.trim() === '...'));
  if (end < 0) return { fields: {}, body: text };
  const fields: Record<string, string> = {};
  const indented = (l: string) => l.startsWith(' ') || l.startsWith('\t');
  let i = 1;
  while (i < end) {
    const m = lines[i]!.match(/^([A-Za-z0-9_-]+)\s*:(?:\s+(.*))?$/) ?? lines[i]!.match(/^([A-Za-z0-9_-]+)\s*:$/);
    i++;
    if (!m) continue;
    const key = m[1]!;
    let value = (m[2] ?? '').trim();
    // the following indented (or blank) lines
    const more: string[] = [];
    while (i < end && (indented(lines[i]!) || lines[i]!.trim() === '')) more.push(lines[i++]!);
    while (more.length && more[more.length - 1]!.trim() === '') more.pop();
    if (/^[>|][-+0-9]*$/.test(value)) {
      const parts = more.map((l) => l.trim());
      value = value.startsWith('>') ? parts.filter(Boolean).join(' ') : parts.join('\n');
    } else if (value.startsWith('"') || value.startsWith("'")) {
      value = unquote([value, ...more.map((l) => l.trim())].filter(Boolean).join(' '));
    } else if (value) {
      value = [value, ...more.map((l) => l.trim())].filter(Boolean).join(' ');
      const hash = value.indexOf(' #');
      if (hash >= 0) value = value.slice(0, hash);
    }
    fields[key] = value.trim();
  }
  return { fields, body: lines.slice(end + 1).join('\n') };
}

/** The first meaningful line of a markdown body (a command without a description). */
function firstLine(body: string): string {
  for (const l of body.split('\n')) {
    const s = l.replace(/^#+\s*/, '').trim();
    if (s) return cut(s, 200);
  }
  return '';
}

function names(dir: string): string[] {
  try {
    return readdirSync(dir)
      .filter((n) => !n.startsWith('.'))
      .sort()
      .slice(0, MAX_ENTRIES);
  } catch {
    return [];
  }
}

const isFile = (p: string) => {
  try {
    return statSync(p).isFile();
  } catch {
    return false;
  }
};
const isDir = (p: string) => {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
};

/** The real path of `path`, or of its nearest folder that exists (a file not written yet). */
function realOf(path: string): string | null {
  for (let p = path; ; p = dirname(p)) {
    try {
      return realpathSync(p);
    } catch {
      if (dirname(p) === p) return null;
    }
  }
}

/**
 * Whether `path` really lies in the project folder. A repository can carry symlinks
 * (`.claude/agents/x.md -> ~/.bashrc`): what leads out of the project is neither listed nor written.
 */
function inProject(root: string, path: string): boolean {
  const base = realOf(root);
  const real = realOf(path);
  return Boolean(base && real) && (real === base || real!.startsWith(base + sep));
}

/** The files of a subagent / command folder the hub may show and change: all of a user folder, of a project one those inside the project. */
const allowed = (d: ExtensionDir, root: string | null) => (path: string) => d.scope !== 'project' || !root || inProject(root, path);

function skillsIn({ dir, scope }: ExtensionDir): SkillInfo[] {
  return names(dir).flatMap((n) => {
    const path = join(dir, n, 'SKILL.md');
    if (!isFile(path)) return [];
    const { fields } = parseFrontmatter(readHead(path));
    return [{ name: fields.name || n, description: cut(fields.description ?? '', 1000), path, scope }];
  });
}

function agentsIn(d: ExtensionDir, root: string | null): SubagentInfo[] {
  const { dir, scope } = d;
  const ok = allowed(d, root);
  return names(dir).flatMap((n) => {
    const path = join(dir, n);
    if (!n.endsWith('.md') || !isFile(path) || !ok(path)) return [];
    const { fields } = parseFrontmatter(readHead(path));
    return [{ name: fields.name || n.slice(0, -3), description: cut(fields.description ?? '', 1000), model: fields.model || null, path, scope }];
  });
}

function commandsIn(d: ExtensionDir, root: string | null): CommandInfo[] {
  const { dir, scope } = d;
  const ok = allowed(d, root);
  const one = (path: string, name: string): CommandInfo => {
    const { fields, body } = parseFrontmatter(readHead(path));
    return { name, description: cut(fields.description || firstLine(body), 1000), path, scope };
  };
  return names(dir).flatMap((n) => {
    const path = join(dir, n);
    if (n.endsWith('.md') && isFile(path)) return ok(path) ? [one(path, n.slice(0, -3))] : [];
    // a sub-folder is a namespace: frontend/review.md → frontend:review
    if (isDir(path))
      return names(path)
        .filter((m) => m.endsWith('.md') && isFile(join(path, m)) && ok(join(path, m)))
        .map((m) => one(join(path, m), `${n}:${m.slice(0, -3)}`));
    return [];
  });
}

function rulesOf(layout: ExtensionLayout): RulesFileInfo[] {
  return layout.rules.flatMap((r) => {
    const exists = isFile(r.path);
    if (r.ifExists && !exists) return [];
    const size = exists ? statSync(r.path).size : 0;
    const preview = exists ? cut(readHead(r.path, 4096), 300).trimEnd() || null : null;
    return [{ label: r.label, path: r.path, scope: r.scope, exists, size, preview }];
  });
}

/** The folder of `?project=<id>` (null without one). */
export function projectDirOf(id: string | undefined): string | null {
  if (!id) return null;
  const p = projects.get(id);
  if (!p) throw new HttpError(404, 'Project not found');
  return p.path;
}

function layoutOf(kind: string, projectDir: string | null): ExtensionLayout {
  const agent = agentOr404(kind);
  return agent.extensions?.(projectDir) ?? { skills: [], rules: [], agents: [], commands: [] };
}

/** The folder a new file of `scope` goes to: the first of that scope that exists, else the first. */
function targetDir(dirs: ExtensionDir[], scope: 'user' | 'project'): string | null {
  const of = dirs.filter((d) => d.scope === scope);
  return (of.find((d) => isDir(d.dir)) ?? of[0])?.dir ?? null;
}

const targetsOf = (dirs: ExtensionDir[]): ExtensionTargets => ({ user: targetDir(dirs, 'user'), project: targetDir(dirs, 'project') });

export function extensionsOf(kind: string, projectDir: string | null): HarnessExtensions {
  const layout = layoutOf(kind, projectDir);
  const more = layout.more?.() ?? {};
  return {
    pluginsHowTo: layout.pluginsHowTo ?? null,
    targets: { agents: targetsOf(layout.agents), commands: targetsOf(layout.commands) },
    kind,
    skills: [...layout.skills, ...(more.skills ?? [])].flatMap(skillsIn),
    rules: rulesOf(layout),
    agents: [...layout.agents.flatMap((d) => agentsIn(d, projectDir)), ...(more.agents ?? [])],
    commands: layout.commands.flatMap((d) => commandsIn(d, projectDir)),
    plugins: more.plugins ?? [],
  };
}

/** Only a rules file the listing names can be opened or saved — never an arbitrary path. */
function listedRules(kind: string, projectDir: string | null, path: string | undefined): string {
  if (!path) throw new HttpError(400, 'path is required');
  const hit = rulesOf(layoutOf(kind, projectDir)).find((r) => r.path === path);
  if (!hit) throw new HttpError(403, 'Not a rules file of this agent');
  return hit.path;
}

export function readRules(kind: string, projectDir: string | null, path: string | undefined): RulesFileContent {
  const p = listedRules(kind, projectDir, path);
  if (!existsSync(p)) return { path: p, exists: false, content: '' };
  if (statSync(p).size > MAX_RULES) throw new HttpError(413, 'The file is too large to edit here');
  return { path: p, exists: true, content: readFileSync(p, 'utf8') };
}

export function saveRules(kind: string, projectDir: string | null, path: string | undefined, content: string): RulesFileContent {
  const p = listedRules(kind, projectDir, path);
  if (Buffer.byteLength(content) > MAX_RULES) throw new HttpError(413, 'content: at most 1 MB');
  writeConfig(p, content, false);
  return { path: p, exists: true, content };
}

/**
 * A skill, subagent or command file the listing names, read-only (markdown files only: an
 * agent defined inside a JSON config is never served, the config may hold secrets).
 */
export function readListedFile(kind: string, projectDir: string | null, path: string | undefined): RulesFileContent {
  if (!path) throw new HttpError(400, 'path is required');
  const ext = extensionsOf(kind, projectDir);
  const listed = [...ext.skills, ...ext.agents, ...ext.commands].some((x) => x.path === path);
  if (!listed || !path.endsWith('.md')) throw new HttpError(403, 'Not an extension file of this agent');
  if (!isFile(path)) return { path, exists: false, content: '' };
  if (statSync(path).size > MAX_RULES) throw new HttpError(413, 'The file is too large to show here');
  return { path, exists: true, content: readFileSync(path, 'utf8') };
}

export const extensionsAll = (projectDir: string | null): HarnessExtensionsAll => ({ agents: AGENTS.map((a) => extensionsOf(a.kind, projectDir)) });

const ITEM_NAME = /^[A-Za-z0-9_-]{1,64}$/;
const MAX_BODY = 256 * 1024;

/** Move a subagent or command file into the hub trash (<data>/trash/extensions). */
function toTrash(path: string, kind: string): void {
  const dir = join(config.dataDir, 'trash', 'extensions');
  mkdirSync(dir, { recursive: true });
  let target = join(dir, `${Date.now()}-${kind}-${basename(path)}`);
  for (let i = 2; existsSync(target); i++) target = join(dir, `${Date.now()}-${kind}-${i}-${basename(path)}`);
  try {
    renameSync(path, target);
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code !== 'EXDEV') throw e;
    cpSync(path, target);
    rmSync(path, { force: true });
  }
}

/** Plain words YAML reads as something else than the string (null, booleans in both YAML versions, numbers). */
const YAML_WORD = /^(null|true|false|yes|no|on|off|y|n|nan|inf|infinity)$/i;

/**
 * A frontmatter value: plain only when YAML reads it back as the same string — it starts with a
 * letter (a leading `-` opens a list, a digit may be a number or a date) and is no YAML word;
 * JSON-quoted (valid YAML) otherwise. `yaml_value` in items.rs is the same.
 */
export const yamlValue = (v: string) => (/^[A-Za-z][A-Za-z0-9 _./-]*$/.test(v) && !v.endsWith(' ') && !YAML_WORD.test(v) ? v : JSON.stringify(v));

/**
 * A new subagent or command: `<name>.md` with frontmatter in the target folder of `scope` of
 * every picked agent. All targets are checked before any is written; an existing file is
 * replaced only with `replace` (the old one goes to the hub trash).
 */
export function createItem(type: 'agents' | 'commands', input: ExtensionCreateInput, projectDir: string | null): HarnessExtensionsAll {
  const name = input.name.trim();
  if (!ITEM_NAME.test(name)) throw new HttpError(400, 'name: letters, digits, - and _ (at most 64)');
  if (type === 'agents' && !input.description.trim()) throw new HttpError(400, 'description is required');
  if (!input.body.trim()) throw new HttpError(400, type === 'agents' ? 'instructions are required' : 'the prompt is required');
  if (Buffer.byteLength(input.body) > MAX_BODY) throw new HttpError(413, 'body: at most 256 KB');
  if (input.scope === 'project' && !projectDir) throw new HttpError(400, 'Pick a project for a project subagent or command');
  if (!input.agents.length) throw new HttpError(400, 'Pick at least one agent');
  const what = type === 'agents' ? 'subagents' : 'commands';
  // every file in the way is named: `replace` swaps them all
  const taken: { label: string; file: string }[] = [];
  const files = [...new Set(input.agents)].map((kind) => {
    const agent = agentOr404(kind);
    const layout = layoutOf(agent.kind, projectDir);
    const dir = targetDir(layout[type], input.scope);
    if (!dir) throw new HttpError(400, `${agent.label} has no ${input.scope === 'project' ? 'project ' : ''}${what}`);
    const file = join(dir, `${name}.md`);
    // a project's folder may be a symlink out of the project (a cloned repository): nothing is written through it
    if (input.scope === 'project' && projectDir && !inProject(projectDir, dir))
      throw new HttpError(409, `${dir} leads out of the project folder — the hub does not write there`);
    if (existsSync(file) && !input.replace) taken.push({ label: agent.label, file });
    const fields: [string, string][] =
      type === 'commands'
        ? input.description.trim()
          ? [['description', input.description.trim()]]
          : []
        : layout.subagentMode
          ? [
              ['description', input.description.trim()],
              ['mode', layout.subagentMode],
            ]
          : [
              ['name', name],
              ['description', input.description.trim()],
            ];
    const head = fields.length ? `---\n${fields.map(([k, v]) => `${k}: ${yamlValue(v)}`).join('\n')}\n---\n\n` : '';
    const text = `${head}${input.body.trim()}\n`;
    return { kind: agent.kind, file, text };
  });
  if (taken.length === 1) throw new HttpError(409, `${taken[0]!.label} already has “${name}” (${taken[0]!.file}) — pass replace to swap it (the old one goes to the hub trash)`);
  if (taken.length)
    throw new HttpError(409, `${taken.map((x) => x.label).join(', ')} already have “${name}” (${taken.map((x) => x.file).join(', ')}) — pass replace to swap them (the old ones go to the hub trash)`);
  for (const f of files) {
    if (existsSync(f.file)) toTrash(f.file, f.kind);
    writeConfig(f.file, f.text, false);
  }
  return extensionsAll(projectDir);
}

/** A subagent or command markdown file of the agent's user or project folders (the only ones it may change). */
function writableItem(kind: string, projectDir: string | null, path: string | undefined): string {
  if (!path) throw new HttpError(400, 'path is required');
  const ext = extensionsOf(kind, projectDir);
  const hit = [...ext.agents, ...ext.commands].find((x) => x.path === path);
  if (!hit || hit.scope === 'plugin' || !path.endsWith('.md')) throw new HttpError(403, 'Not a subagent or command file of this agent');
  return path;
}

export function saveItem(kind: string, projectDir: string | null, path: string | undefined, content: string): RulesFileContent {
  const p = writableItem(kind, projectDir, path);
  if (Buffer.byteLength(content) > MAX_RULES) throw new HttpError(413, 'content: at most 1 MB');
  writeConfig(p, content, false);
  return { path: p, exists: true, content };
}

export function deleteItem(kind: string, projectDir: string | null, path: string | undefined): HarnessExtensionsAll {
  const p = writableItem(kind, projectDir, path);
  if (existsSync(p)) toTrash(p, kind);
  return extensionsAll(projectDir);
}
