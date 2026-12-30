import type { MessageKey } from '../../i18n/index.ts';

/**
 * The pages of the sidebar and the palette. `mark` stands in when it is
 * collapsed. A page with `owner` shows nothing to a member.
 */
export const pages: { href: string; label: MessageKey; mark: string; owner?: boolean }[] = [
  { href: '/', label: 'nav.overview', mark: '◉' },
  { href: '/projects', label: 'projects.title', mark: '▤' },
  { href: '/databases', label: 'databases.title', mark: '◫' },
  { href: '/backups', label: 'backups.title', mark: '↥', owner: true },
  { href: '/dns-providers', label: 'dns.title', mark: '◇', owner: true },
  { href: '/containers', label: 'docker.title', mark: '▦', owner: true },
  { href: '/services', label: 'services.title', mark: '▥', owner: true },
  { href: '/servers', label: 'servers.title', mark: '▣' },
  { href: '/audit', label: 'audit.title', mark: '≡', owner: true },
  { href: '/settings', label: 'settings.title', mark: '⚙', owner: true },
  { href: '/users', label: 'users.title', mark: '◍', owner: true },
  { href: '/account', label: 'nav.account', mark: '◎' },
];
