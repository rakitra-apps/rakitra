import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { t } from '../i18n/index.ts';
import BackupTable from './BackupTable.svelte';
import ScheduleForm from './ScheduleForm.svelte';

afterEach(cleanup);

const stored = {
  id: 'b1',
  name: 'shop-1',
  state: 'stored',
  created_at_unix_ms: 0,
  size_bytes: 2048,
  error: null,
};
const failed = { ...stored, id: 'b2', state: 'failed', size_bytes: null, error: 'disk full' };
const button = (name: string) => screen.getByRole('button', { name });

describe('BackupTable', () => {
  it('says when there is no backup', () => {
    render(BackupTable, { backups: [] });
    expect(screen.getByText(t('backups.empty'))).toBeTruthy();
  });

  it('offers to restore only a stored backup, and only when asked to', async () => {
    const onrestore = vi.fn();
    render(BackupTable, { backups: [stored, failed], onrestore });
    expect(screen.getByText('disk full')).toBeTruthy();
    await fireEvent.click(button(t('backups.restore')));
    expect(onrestore).toHaveBeenCalledExactlyOnceWith(stored);

    cleanup();
    render(BackupTable, { backups: [stored] });
    expect(screen.queryByRole('button')).toBeNull();
  });
});

describe('ScheduleForm', () => {
  const type = (label: string, value: string) =>
    fireEvent.input(screen.getByLabelText(label), { target: { value } });

  it('starts at once a day and saves what is typed, with nothing to stop', async () => {
    const onsave = vi.fn();
    const view = render(ScheduleForm, { schedule: null, busy: false, onsave, onstop: vi.fn() });
    expect(screen.getByText(t('backups.unscheduled'))).toBeTruthy();
    expect(screen.queryByRole('button', { name: t('backups.stop') })).toBeNull();
    await type(t('backups.every'), '6');
    await fireEvent.submit(view.container.querySelector('form') as HTMLFormElement);
    expect(onsave).toHaveBeenCalledWith({ interval_hours: 6, keep: 7 });
  });

  it('starts at the schedule there is and can stop it', async () => {
    const onstop = vi.fn();
    const schedule = { interval_hours: 12, keep: 3 };
    const view = render(ScheduleForm, { schedule, busy: false, onsave: vi.fn(), onstop });
    expect(view.container.textContent).toContain(t('backups.scheduled', { hours: 12, keep: 3 }));
    await fireEvent.click(button(t('backups.stop')));
    expect(onstop).toHaveBeenCalledOnce();
  });
});
