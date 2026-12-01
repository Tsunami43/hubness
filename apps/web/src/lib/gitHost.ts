/**
 * Git hosts as the person types them (a clone URL, a host of a login): the host part, which
 * hosting it is, and where a token for it is made. Pure, tested in
 * apps/server/test/web-logic4.test.ts.
 */

/**
 * The host part of what was typed: `https://gitlab.example.com/group/repo` → `gitlab.example.com`.
 * A `:port` stays (`host:8443`); in the scp-like form `git@host:group/repo` what follows the
 * colon is a path, also when it starts with digits (`git@host:1234/repo`); an IPv6 address
 * keeps its brackets (`[::1]:3000`).
 */
export function hostOf(input: string): string {
  const s = input.trim().toLowerCase();
  const scheme = /^[a-z][a-z0-9+.-]*:\/\//;
  const withScheme = scheme.test(s);
  const authority = s.replace(scheme, '').replace(/[/?#].*$/, '');
  const at = authority.lastIndexOf('@');
  const host = authority.slice(at + 1);
  const v6 = host.match(/^\[[0-9a-f:.]+\](:\d+)?/);
  if (v6) return v6[0];
  // scp-like: no scheme, a user before the host
  if (!withScheme && at >= 0) return host.replace(/:.*$/, '');
  return host.replace(/:(?!\d+$).*$/, '');
}

export type Hosting = 'github' | 'gitlab' | 'gitea' | 'bitbucket';

/** Token pages, opened with the scopes git needs already filled in where the hosting allows it. */
const TOKEN_PAGES: Record<Hosting, (host: string) => string> = {
  // a classic token: fine-grained ones can't be prefilled; `workflow` lets pushes touch CI files
  github: (h) => `https://${h}/settings/tokens/new?scopes=repo,workflow&description=hubness`,
  gitlab: (h) => `https://${h}/-/user_settings/personal_access_tokens?name=hubness&scopes=read_repository,write_repository`,
  gitea: (h) => `https://${h}/user/settings/applications`,
  bitbucket: () => 'https://id.atlassian.com/manage-profile/security/api-tokens',
};

/** The hosting behind a host, when its name says so. */
export function hostingOf(host: string): Hosting | null {
  if (host === 'github.com' || host.startsWith('github.')) return 'github';
  if (host === 'gitlab.com' || /(^|[.-])gitlab([.-]|$)/.test(host)) return 'gitlab';
  if (host === 'codeberg.org' || /(^|[.-])(gitea|forgejo)([.-]|$)/.test(host)) return 'gitea';
  if (host === 'bitbucket.org') return 'bitbucket';
  return null;
}

/** Where to create a token for `host`: one page for a known hosting, the likely ones for another domain. */
export function tokenPages(host: string): { label: string | null; url: string }[] {
  if (!/^[a-z0-9.-]+\.[a-z]{2,}(:\d+)?$/.test(host)) return [];
  const known = hostingOf(host);
  if (known) return [{ label: null, url: TOKEN_PAGES[known](host) }];
  // self-hosted on a custom domain: most often GitLab, else Gitea / Forgejo
  return [
    { label: 'GitLab', url: TOKEN_PAGES.gitlab(host) },
    { label: 'Gitea / Forgejo', url: TOKEN_PAGES.gitea(host) },
  ];
}
