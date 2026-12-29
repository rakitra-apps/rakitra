/** How the databases and backups of the API are shown. */
import type { components } from './api/schema';
import type { MessageKey } from './i18n/index.ts';

type Status = 'online' | 'warning' | 'offline' | 'info';
export interface Shown {
  status: Status;
  label: MessageKey;
}

/** A database that is neither ready nor being worked on did not start. */
export function databaseStatus(
  database: Pick<components['schemas']['DatabaseInfo'], 'ready' | 'busy'>,
): Shown {
  if (database.busy) return { status: 'info', label: 'databases.busy' };
  return database.ready
    ? { status: 'online', label: 'databases.ready' }
    : { status: 'offline', label: 'databases.failed' };
}

/** The state of a backup or of a restore. */
export function taskStatus(state: string): Shown {
  switch (state) {
    case 'running':
      return { status: 'info', label: 'backups.running' };
    case 'stored':
      return { status: 'online', label: 'backups.stored' };
    case 'done':
      return { status: 'online', label: 'backups.done' };
    default:
      return { status: 'offline', label: 'backups.failed' };
  }
}
