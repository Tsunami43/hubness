import * as linguist from 'linguist-languages';

/**
 * Language lookup tables from the GitHub Linguist data, shared by both servers: languages.ts
 * uses them at runtime, crates/server/build/languages.mjs generates the Rust table from them.
 * Ambiguous extensions are resolved by a preference table (Linguist resolves them with
 * content heuristics). Keep this module free of hub imports and side effects.
 */

export type Lang = { name: string; type: string; color?: string; extensions?: string[]; filenames?: string[] };
const LANGS = Object.values(linguist as unknown as Record<string, Lang>).filter((l) => l && typeof l === 'object' && 'type' in l);

const PREFER: Record<string, string> = {
  '.ts': 'TypeScript',
  '.h': 'C',
  '.m': 'Objective-C',
  '.pl': 'Perl',
  '.pm': 'Perl',
  '.r': 'R',
  '.cs': 'C#',
  '.fs': 'F#',
  '.rs': 'Rust',
  '.sql': 'SQL',
  '.md': 'Markdown',
  '.v': 'Verilog',
  '.inc': 'PHP',
  '.cls': 'Apex',
  '.l': 'Lex',
  '.mod': 'Modula-2',
  '.toc': 'TeX',
  '.html': 'HTML',
  '.json': 'JSON',
  '.yml': 'YAML',
  '.yaml': 'YAML',
};

/** Lookup tables: lower-case extension → language, exact file name → language. */
export const byExt = new Map<string, Lang>();
export const byName = new Map<string, Lang>();
const rank = (l: Lang) => (l.type === 'programming' ? 0 : l.type === 'markup' ? 1 : 2);
for (const l of LANGS) {
  for (const e of l.extensions ?? []) {
    const key = e.toLowerCase();
    const cur = byExt.get(key);
    if (!cur || rank(l) < rank(cur)) byExt.set(key, l);
  }
  for (const f of l.filenames ?? []) byName.set(f, l);
}
for (const [ext, name] of Object.entries(PREFER)) {
  const l = LANGS.find((x) => x.name === name);
  if (l) byExt.set(ext, l);
}
