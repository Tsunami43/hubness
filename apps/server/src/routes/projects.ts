import { basename } from 'node:path';
import { Hono } from 'hono';
import { z } from 'zod';
import { groups, sessions } from '../db/index.ts';
import {
  assertRemovable,
  cloneRepo,
  createGroup,
  createRepo,
  deletableFolder,
  deleteFolder,
  deleteGroup,
  discoverRepos,
  groupAgentContext,
  groupDetail,
  groupOr404,
  groupProjects,
  importProjects,
  listProjects,
  projectDetail,
  projectOr404,
  refreshGroupRepos,
  removeProject,
  setDefaultInstructions,
  setDefaultPermission,
  setSessionInstructions,
  settings,
  updateGroup,
  updateProject,
} from '../catalog.ts';
import { createManifest, manifestResponse } from '../manifest.ts';
import { composeStopsDone, stopProjectProcesses } from '../runs.ts';
import { stopContainer } from '../environments.ts';
import { createGitLogin, deleteGitLogin, ghLogin, gitLoginInfo, gitLoginsOf, listGitLogins, setGitLoginBindings, updateGitLogin } from '../git-auth.ts';
import { checkGitLogin, gitLoginAvatar } from '../git-login-check.ts';
import { remoteHosts, syncAuthor } from '../git.ts';
import { createMcpServer, deleteMcpServer, listMcpServers, mcpBindings, setMcpBindings, updateMcpServer } from '../project-mcp.ts';
import { createSsh, deleteSsh, listSsh, setSshBindings, SshBindings, sshBindings, SshCreate, SshPatch, testSsh, updateSsh } from '../ssh.ts';
import { HttpError } from '../errors.ts';
import { isActive, removeSessionLog, stopSession } from '../runtime.ts';
import { parseBody, PermissionModeSchema, shortText, TermSizeSchema } from './http.ts';

/** Projects and groups, hub settings, the project manifest, git logins per host. */
export const projectRoutes = new Hono();

const Import = z.object({ paths: z.array(z.string()).min(1, 'paths must be a non-empty list of folders'), groupId: z.string().optional() });
const Settings = z
  .object({ defaultPermission: PermissionModeSchema.optional(), defaultInstructions: z.string().optional(), sessionInstructions: z.string().optional() })
  .refine((b) => b.defaultPermission !== undefined || b.defaultInstructions !== undefined || b.sessionInstructions !== undefined, 'Nothing to save');
const NewRepo = z.object({ name: shortText().optional(), groupId: z.string().optional() });
const Clone = TermSizeSchema.extend({ url: z.string().max(2000), name: shortText().optional(), groupId: z.string().optional(), loginId: z.string().nullable().optional() });
// lengths and folder rules are checked by the catalog with specific messages
const GroupFields = z.object({
  name: z.string().optional(),
  description: z.string().optional(),
  instructions: z.string().optional(),
  folder: z.string().nullish(),
  projectIds: z.array(z.string()).optional(),
});
const ProjectPatch = z.object({ name: z.string().optional(), description: z.string().optional(), instructions: z.string().optional() });
// lengths and line rules are checked by git-auth with specific messages
const GitLoginKind = z.enum(['token', 'password'], { error: 'kind must be token or password' });
const GitLoginNew = z.object({
  host: z.string(),
  name: z.string().optional(),
  username: z.string(),
  kind: GitLoginKind,
  secret: z.string(),
  authorName: z.string().optional(),
  authorEmail: z.string().optional(),
  isDefault: z.boolean().optional(),
});
const GitLoginPatch = GitLoginNew.partial();
const GitLoginBindings = z.object({ bindings: z.array(z.object({ loginId: z.string(), agents: z.boolean().nullish() })).max(100) });
const GhLogin = TermSizeSchema.extend({ host: z.string(), loginId: z.string().optional() });
// lengths and name rules are checked by project-mcp with specific messages
const McpValues = z.record(z.string(), z.string().nullable());
const McpServerFields = z.object({
  name: z.string().optional(),
  transport: z.enum(['stdio', 'http', 'sse'], { error: 'transport: stdio, http or sse' }).optional(),
  command: z.string().optional(),
  args: z.array(z.string()).optional(),
  url: z.string().optional(),
  env: McpValues.optional(),
  headers: McpValues.optional(),
  description: z.string().optional(),
  catalog: z.string().optional(),
});
const McpBindings = z.object({ bindings: z.array(z.object({ serverId: z.string(), note: z.string().optional() })).max(100) });

// ---------- projects ----------

projectRoutes.get('/projects', (c) => c.json(listProjects()));
/** Repositories in a folder (default: the projects folder) not yet added to the hub: import suggestions. */
projectRoutes.get('/projects/discover', (c) => c.json(discoverRepos(c.req.query('path'))));
projectRoutes.post('/projects/import', async (c) => c.json(importProjects(await parseBody(c, Import)), 201));
projectRoutes.post('/projects/new-repo', async (c) => c.json(await createRepo(await parseBody(c, NewRepo)), 201));
/** Clone by URL is a terminal job (/api/jobs/:id/stream); the project appears after a successful git clone. */
projectRoutes.post('/projects/clone', async (c) => c.json(cloneRepo(await parseBody(c, Clone)), 201));

projectRoutes.get('/projects/:id', async (c) => c.json(await projectDetail(c.req.param('id'))));
projectRoutes.patch('/projects/:id', async (c) => c.json(updateProject(c.req.param('id'), await parseBody(c, ProjectPatch))));

/**
 * Remove a project from the hub; the project's processes and container are stopped. Files stay
 * on disk unless `?files=1&confirm=<folder name>`: then the repository folder is deleted too
 * (irreversible; the folder name guards against an accidental call).
 */
projectRoutes.delete('/projects/:id', async (c) => {
  const id = c.req.param('id');
  const withFiles = c.req.query('files') === '1';
  const p = assertRemovable(id, isActive);
  const dir = withFiles ? deletableFolder(p) : null;
  if (dir && c.req.query('confirm') !== basename(dir)) throw new HttpError(400, 'confirm must be the name of the project folder');
  stopProjectProcesses(id);
  // agents that only linger after their answer (background tasks) go with the project
  const gone = sessions.list({ projectId: id, archived: 'all' });
  for (const s of gone) stopSession(s.id);
  await stopContainer(id);
  // a compose stop reads its file from the folder: let it end before the folder goes
  if (dir) await composeStopsDone(id);
  if (dir) deleteFolder(dir);
  removeProject(id, isActive);
  // the sessions went with the project: so does their raw agent output
  for (const s of gone) removeSessionLog(s.id);
  return c.json({ ok: true, deleted: dir });
});

// ---------- settings ----------

projectRoutes.get('/settings', (c) => c.json(settings()));
projectRoutes.put('/settings', async (c) => {
  // the projects folder is fixed (~/hub/projects); default permission and instructions are settings
  const b = await parseBody(c, Settings);
  if (b.defaultPermission !== undefined) setDefaultPermission(b.defaultPermission);
  if (b.defaultInstructions !== undefined) setDefaultInstructions(b.defaultInstructions);
  if (b.sessionInstructions !== undefined) setSessionInstructions(b.sessionInstructions);
  return c.json(settings());
});

// ---------- project groups ----------

projectRoutes.get('/groups', (c) => c.json(groups.list()));
projectRoutes.get('/groups/:id', (c) => c.json(groupDetail(c.req.param('id'))));
projectRoutes.post('/groups', async (c) => c.json(createGroup(await parseBody(c, GroupFields)), 201));
projectRoutes.patch('/groups/:id', async (c) => c.json(updateGroup(c.req.param('id'), await parseBody(c, GroupFields))));
projectRoutes.delete('/groups/:id', (c) => {
  const id = c.req.param('id');
  // read before the group's sessions are gone; agents lingering after their answer go with it
  const lingering = sessions.list({ groupId: id, archived: 'all' });
  deleteGroup(id, isActive);
  for (const s of lingering) {
    stopSession(s.id);
    removeSessionLog(s.id);
  }
  return c.json({ ok: true });
});
/** Aggregated context the agent will receive in a group session (preview). */
projectRoutes.get('/groups/:id/context', async (c) => {
  const g = groupOr404(c.req.param('id'));
  await refreshGroupRepos(g);
  return c.json({ context: groupAgentContext(groupOr404(g.id)) });
});

// ---------- .hub/hub.yaml manifest ----------

projectRoutes.get('/projects/:id/manifest', async (c) => c.json(await manifestResponse(projectOr404(c.req.param('id')))));
projectRoutes.post('/projects/:id/manifest', async (c) => {
  const p = projectOr404(c.req.param('id'));
  createManifest(p);
  return c.json(await manifestResponse(p), 201);
});

// ---------- git logins (System → Git access) and their project / group bindings ----------

/** Hosts of the member repositories' remotes. */
async function groupRemoteHosts(groupId: string): Promise<string[]> {
  const g = groupOr404(groupId);
  return [...new Set((await Promise.all(groupProjects(g).map((p) => remoteHosts(p.path).catch(() => [])))).flat())];
}

projectRoutes.get('/git-logins', (c) => c.json(listGitLogins()));
projectRoutes.post('/git-logins', async (c) => c.json(createGitLogin(await parseBody(c, GitLoginNew)), 201));
/** Sign in to a GitHub host with the GitHub CLI: a terminal job; the token renews `loginId` or the account's login, else is a new one. */
projectRoutes.post('/git-logins/gh-login', async (c) => c.json(ghLogin(await parseBody(c, GhLogin)), 201));
projectRoutes.get('/git-logins/:id', (c) => c.json(gitLoginInfo(c.req.param('id'))));
projectRoutes.patch('/git-logins/:id', async (c) => c.json(updateGitLogin(c.req.param('id'), await parseBody(c, GitLoginPatch))));
projectRoutes.delete('/git-logins/:id', (c) => c.json(deleteGitLogin(c.req.param('id'))));
/** Ask the host whether it still accepts the login; refreshes the account name and picture. */
projectRoutes.post('/git-logins/:id/check', async (c) => c.json(await checkGitLogin(c.req.param('id'))));
projectRoutes.get('/git-logins/:id/avatar', (c) => {
  const a = gitLoginAvatar(c.req.param('id'));
  // an image and nothing else, whatever the host sent
  return c.body(a.data as Uint8Array<ArrayBuffer>, 200, {
    'content-type': a.type,
    'cache-control': 'private, max-age=86400',
    'x-content-type-options': 'nosniff',
    'content-security-policy': "default-src 'none'; sandbox",
  });
});
projectRoutes.get('/projects/:id/git-logins', async (c) => {
  const p = projectOr404(c.req.param('id'));
  return c.json(gitLoginsOf({ project: p.id }, await remoteHosts(p.path)));
});
projectRoutes.put('/projects/:id/git-logins', async (c) => {
  const p = projectOr404(c.req.param('id'));
  setGitLoginBindings({ project: p.id }, (await parseBody(c, GitLoginBindings)).bindings);
  await syncAuthor(p.path, p.id);
  return c.json(gitLoginsOf({ project: p.id }, await remoteHosts(p.path)));
});
projectRoutes.get('/groups/:id/git-logins', async (c) => {
  const g = groupOr404(c.req.param('id'));
  return c.json(gitLoginsOf({ group: g.id }, await groupRemoteHosts(g.id)));
});
projectRoutes.put('/groups/:id/git-logins', async (c) => {
  const g = groupOr404(c.req.param('id'));
  setGitLoginBindings({ group: g.id }, (await parseBody(c, GitLoginBindings)).bindings);
  for (const p of groupProjects(g)) await syncAuthor(p.path, p.id);
  return c.json(gitLoginsOf({ group: g.id }, await groupRemoteHosts(g.id)));
});

// ---------- MCP servers the hub keeps for projects and groups (Harness → MCP → For projects) ----------

projectRoutes.get('/mcp-servers', (c) => c.json(listMcpServers()));
projectRoutes.post('/mcp-servers', async (c) => c.json(createMcpServer(await parseBody(c, McpServerFields)), 201));
projectRoutes.patch('/mcp-servers/:id', async (c) => c.json(updateMcpServer(c.req.param('id'), await parseBody(c, McpServerFields))));
projectRoutes.delete('/mcp-servers/:id', (c) => {
  deleteMcpServer(c.req.param('id'));
  return c.json({ ok: true });
});
projectRoutes.get('/projects/:id/mcp-servers', (c) => c.json(mcpBindings({ project: projectOr404(c.req.param('id')).id })));
projectRoutes.put('/projects/:id/mcp-servers', async (c) => {
  const p = projectOr404(c.req.param('id'));
  return c.json(setMcpBindings({ project: p.id }, (await parseBody(c, McpBindings)).bindings));
});
projectRoutes.get('/groups/:id/mcp-servers', (c) => c.json(mcpBindings({ group: groupOr404(c.req.param('id')).id })));
projectRoutes.put('/groups/:id/mcp-servers', async (c) => {
  const g = groupOr404(c.req.param('id'));
  return c.json(setMcpBindings({ group: g.id }, (await parseBody(c, McpBindings)).bindings));
});

// ---------- SSH connections (Settings → SSH) and their project / group bindings ----------

projectRoutes.get('/ssh', (c) => c.json(listSsh()));
projectRoutes.post('/ssh', async (c) => c.json(createSsh(await parseBody(c, SshCreate)), 201));
projectRoutes.patch('/ssh/:id', async (c) => c.json(updateSsh(c.req.param('id'), await parseBody(c, SshPatch))));
projectRoutes.delete('/ssh/:id', (c) => {
  deleteSsh(c.req.param('id'));
  return c.json({ ok: true });
});
projectRoutes.post('/ssh/:id/test', async (c) => c.json(await testSsh(c.req.param('id'))));
projectRoutes.get('/projects/:id/ssh', (c) => {
  projectOr404(c.req.param('id'));
  return c.json(sshBindings({ project: c.req.param('id') }));
});
projectRoutes.put('/projects/:id/ssh', async (c) => {
  projectOr404(c.req.param('id'));
  return c.json(setSshBindings({ project: c.req.param('id') }, await parseBody(c, SshBindings)));
});
projectRoutes.get('/groups/:id/ssh', (c) => {
  if (!groups.get(c.req.param('id'))) throw new HttpError(404, 'Group not found');
  return c.json(sshBindings({ group: c.req.param('id') }));
});
projectRoutes.put('/groups/:id/ssh', async (c) => {
  if (!groups.get(c.req.param('id'))) throw new HttpError(404, 'Group not found');
  return c.json(setSshBindings({ group: c.req.param('id') }, await parseBody(c, SshBindings)));
});

