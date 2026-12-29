import type { MessageKey } from '../../i18n/index.ts';

/** The pages of the sidebar and the palette. `mark` stands in when it is collapsed. */
export const pages: { href: string; label: MessageKey; mark: string }[] = [
  { href: '/', label: 'nav.overview', mark: '◉' },
  { href: '/projects', label: 'projects.title', mark: '▤' },
  { href: '/dns-providers', label: 'dns.title', mark: '◇' },
  { href: '/containers', label: 'docker.title', mark: '▦' },
  { href: '/services', label: 'services.title', mark: '▥' },
  { href: '/servers', label: 'servers.title', mark: '▣' },
  { href: '/audit', label: 'audit.title', mark: '≡' },
  { href: '/settings', label: 'settings.title', mark: '⚙' },
  { href: '/account', label: 'nav.account', mark: '◎' },
];
