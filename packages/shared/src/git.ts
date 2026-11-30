// Git panel: status, branches, history, stashes, operations, logins per host.

// ---- Git ----

export interface GitFile {
  path: string;
  /** For renames — the old path. */
  from?: string;
  /** Index status letter (X from porcelain) or ' '. */
  index: string;
  /** Working tree status letter (Y) or ' '. */
  worktree: string;
  untracked: boolean;
  conflicted: boolean;
}

export interface GitStatus {
  isRepo: boolean;
  branch: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  detached: boolean;
  files: GitFile[];
  /** An operation stopped half-way (conflicts or a paused rebase). */
  state: GitRepoState | null;
  /** Number of stash entries. */
  stashes: number;
}

export type GitRepoState = 'merge' | 'rebase' | 'cherry-pick' | 'revert';

export interface GitStash {
  /** stash@{0} */
  ref: string;
  message: string;
  date: string;
}

export interface GitBranch {
  name: string;
  current: boolean;
  remote: boolean;
  upstream: string | null;
  lastCommit: string;
}

export interface GitCommit {
  hash: string;
  short: string;
  /** Parent hashes (two or more — a merge); the client draws the graph from them. */
  parents: string[];
  subject: string;
  author: string;
  date: string;
  /** Decorations from %D: `HEAD -> main`, `origin/main`, `tag: v1`. */
  refs: string[];
}

export interface GitLogResponse {
  commits: GitCommit[];
  /** More commits exist beyond the limit. */
  more: boolean;
}

export interface GitOpResult {
  ok: boolean;
  output: string;
  /** Set when a network operation failed because the remote refused access. */
  auth?: GitAuthProblem;
}

/**
 * Why the remote refused: missing — no login stored for the host (https) or no key
 * accepted (ssh); rejected — the stored login was refused; hostkey — the ssh host is
 * not in known_hosts.
 */
export interface GitAuthProblem {
  host: string;
  protocol: 'https' | 'ssh';
  reason: 'missing' | 'rejected' | 'hostkey';
}

export type GitLoginKind = 'token' | 'password';

/** A stored git login (the secret itself never leaves the server). A host may have several. */
export interface GitLoginInfo {
  id: string;
  host: string;
  /** What the person calls it ("Work"); '' — the account stands for it. */
  name: string;
  username: string;
  kind: GitLoginKind;
  /** Used by every project on the host that has no login of its own (one per host). */
  isDefault: boolean;
  /**
   * The commit author of the repositories this login pushes: written to their `.git/config`
   * (`user.name`, `user.email`). Empty — the hub leaves the author alone. Filled from the
   * host's account at the first successful check when the person left it empty.
   */
  authorName: string;
  authorEmail: string;
  createdAt: string;
  updatedAt: string;
  /**
   * The last check against the host: `ok` — it accepted the login, `failed` — it refused it,
   * `unknown` — not checked yet, or the host could not say (unreachable, no API the hub knows).
   */
  status: GitLoginStatus;
  /** When it was last checked. */
  checkedAt: string | null;
  /** Who the login is on the host (its name there), when the host told. */
  account: string;
  /** Why the check did not end in `ok`. */
  error: string;
  /** The account has a picture: `GET /api/git-logins/:id/avatar`. */
  avatar: boolean;
}

/** `POST /git-logins` (host, username, kind, secret required) and `PATCH /git-logins/:id` (secret kept when left out). */
export interface GitLoginInput {
  host?: string;
  name?: string;
  username?: string;
  kind?: GitLoginKind;
  secret?: string;
  authorName?: string;
  authorEmail?: string;
  isDefault?: boolean;
}

/** A project's or group's own login for one host. */
export interface GitLoginBinding {
  host: string;
  loginId: string;
  /** The agent's own git (push from a chat) may use this login too. */
  agents: boolean;
}

/** Which login a project / group uses for a host, and why. */
export interface GitLoginChoice {
  host: string;
  /** null — none: git asks, or the host lets anyone read. */
  loginId: string | null;
  agents: boolean;
  /** project / group — bound there; default — the host's default login; none — nothing stored. */
  source: 'project' | 'group' | 'default' | 'none';
  /** The group it comes from (source = group). */
  groupId: string | null;
}

/** `GET /projects/:id/git-logins`, `GET /groups/:id/git-logins`. */
export interface GitLoginsOf {
  bindings: GitLoginBinding[];
  /** Per host of the remotes (https and ssh) and of the bindings: what is used. */
  effective: GitLoginChoice[];
}

export type GitLoginStatus = 'ok' | 'failed' | 'unknown';
