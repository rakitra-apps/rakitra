import type { MessageKey } from '#lib/i18n/index.ts';

export const sections: { path: string; label: MessageKey }[] = [
  { path: '', label: 'apps.overview' },
  { path: '/deployments', label: 'deployments.title' },
  { path: '/logs', label: 'logs.title' },
];
