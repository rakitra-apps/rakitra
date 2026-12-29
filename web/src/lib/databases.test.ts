import { describe, expect, it } from 'vitest';
import { databaseStatus, taskStatus } from './databases.ts';

describe('databaseStatus', () => {
  it('says busy before anything else, then ready or failed', () => {
    expect(databaseStatus({ ready: true, busy: true }).label).toBe('databases.busy');
    expect(databaseStatus({ ready: false, busy: true }).label).toBe('databases.busy');
    expect(databaseStatus({ ready: true, busy: false }).status).toBe('online');
    expect(databaseStatus({ ready: false, busy: false }).status).toBe('offline');
  });
});

describe('taskStatus', () => {
  it('shows an unknown state as failed, never as done', () => {
    expect(taskStatus('running').status).toBe('info');
    expect(taskStatus('stored').status).toBe('online');
    expect(taskStatus('done').status).toBe('online');
    expect(taskStatus('failed').status).toBe('offline');
    expect(taskStatus('').label).toBe('backups.failed');
  });
});
