import type { components } from './api/schema.d.ts';

type State = components['schemas']['CertificateState'];

export function certificateStatus(state: State): 'online' | 'warning' | 'offline' | 'info' {
  if (state === 'valid') return 'online';
  if (state === 'expired') return 'offline';
  return state === 'expiring' || state === 'needs_dns01' ? 'warning' : 'info';
}
