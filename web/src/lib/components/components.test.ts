import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { t } from '../i18n/index.ts';
import AppStatus from './AppStatus.svelte';
import AppTable from './AppTable.svelte';
import BuildLog from './BuildLog.svelte';
import NameForm from './NameForm.svelte';
import ServerUsageCard from './ServerUsageCard.svelte';
import { failure, serve } from './testing.ts';

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const usage = {
  app_id: 'a1',
  measured: true,
  instances: 1,
  cpu: 0.5,
  cpu_usec: 1,
  memory_bytes: 1536,
  sampled_at_unix_ms: 1000,
};

describe('AppStatus', () => {
  it.each([
    [undefined, t('common.loading')],
    [{ ...usage, measured: false }, t('apps.notMeasured')],
    [usage, t('status.online')],
    [{ ...usage, instances: 0 }, t('apps.stopped')],
  ])('writes what is known: %#', (value, label) => {
    render(AppStatus, { usage: value });
    expect(screen.getByText(label, { exact: false })).toBeTruthy();
  });
});

describe('AppTable', () => {
  it('says so when there is no app', () => {
    render(AppTable, { apps: [] });
    expect(screen.getByText(t('apps.empty'))).toBeTruthy();
  });

  it('lists each app with its usage', async () => {
    serve((path) => [200, path.includes('/a1/') ? usage : { ...usage, measured: false }]);
    render(AppTable, {
      apps: [
        { id: 'a1', name: 'web', runtime: 'native', place: 'shop / production' },
        { id: 'a2', name: 'job', runtime: 'podman' },
      ],
    });
    expect(screen.getByRole('link', { name: 'web' }).getAttribute('href')).toBe('/apps/a1');
    expect(screen.getByText('shop / production')).toBeTruthy();
    await vi.waitFor(() =>
      expect(screen.getByText(t('apps.notMeasured'), { exact: false })).toBeTruthy(),
    );
  });
});

describe('BuildLog', () => {
  it('reads until the build ends and says that it did', async () => {
    vi.useFakeTimers();
    const chunks = [
      { text: 'step one\n', next: 9, finished: false },
      { text: '', next: 9, finished: false },
      { text: '', next: 9, finished: true },
    ];
    serve(() => [200, chunks.length > 1 ? chunks.shift() : chunks[0]]);
    const onfinished = vi.fn();
    render(BuildLog, { deployment: 'd1', onfinished });
    await vi.advanceTimersByTimeAsync(3000);
    expect(screen.getByRole('log').textContent).toContain('step one');
    expect(onfinished).toHaveBeenCalledTimes(1);
  });

  it('does not report a build that had ended before', async () => {
    vi.useFakeTimers();
    serve(() => [200, { text: '', next: 0, finished: true }]);
    const onfinished = vi.fn();
    render(BuildLog, { deployment: 'd1', onfinished });
    await vi.advanceTimersByTimeAsync(100);
    expect(onfinished).not.toHaveBeenCalled();
  });

  it('shows a failure, goes on asking, and stops when closed', async () => {
    vi.useFakeTimers();
    let count = 0;
    serve(() => {
      count += 1;
      return [404, failure('not_found')];
    });
    const view = render(BuildLog, { deployment: 'd1', onfinished: () => {} });
    await vi.advanceTimersByTimeAsync(1500);
    expect(screen.getByRole('alert').textContent).toContain('not_found happened');
    expect(count).toBe(2);
    view.unmount();
    await vi.advanceTimersByTimeAsync(5000);
    expect(count).toBe(2);
  });

  it('drops an answer that comes after closing', async () => {
    serve(() => [200, { text: 'late', next: 4, finished: false }]);
    const onfinished = vi.fn();
    render(BuildLog, { deployment: 'd1', onfinished }).unmount();
    await new Promise((resolve) => queueMicrotask(() => resolve(null)));
    expect(onfinished).not.toHaveBeenCalled();
  });
});

describe('NameForm', () => {
  it('clears the name only when it was made', async () => {
    const create = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    const view = render(NameForm, { label: 'Project', create });
    const input = screen.getByLabelText('Project') as HTMLInputElement;
    await fireEvent.input(input, { target: { value: ' shop ' } });
    await fireEvent.submit(view.container.querySelector('form') as HTMLFormElement);
    expect(create).toHaveBeenLastCalledWith('shop');
    expect(input.value).toBe(' shop ');
    await fireEvent.submit(view.container.querySelector('form') as HTMLFormElement);
    await vi.waitFor(() => expect(input.value).toBe(''));
  });
});

describe('ServerUsageCard', () => {
  const server = { id: 's1', name: 'main' };
  const sample = {
    memory_total_bytes: 1024,
    memory_available_bytes: 512,
    disk_total_bytes: 0,
    disk_free_bytes: 0,
    load_1m_milli: 1500,
    load_5m_milli: 0,
    load_15m_milli: 0,
    cpus: 1,
    uptime_secs: 90000,
  };

  it('waits, then shows what the server uses', async () => {
    serve(() => [200, sample]);
    render(ServerUsageCard, { server });
    expect(screen.getByRole('status').textContent).toContain(t('common.loading'));
    await vi.waitFor(() => expect(screen.getByText('1.50 / 0.00 / 0.00')).toBeTruthy());
    expect(screen.getByText(t('servers.uptime', { days: 1, hours: 1 }))).toBeTruthy();
  });

  it('says why nothing can be shown', async () => {
    serve(() => [503, failure('server_offline')]);
    render(ServerUsageCard, { server });
    await vi.waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('server_offline happened'),
    );
    expect(screen.queryByRole('status')).toBeNull();
  });
});

describe('AppTable after two samples', () => {
  it('shows the share of a processor', async () => {
    vi.useFakeTimers();
    let time = 0;
    serve(() => {
      time += 1000;
      return [200, { ...usage, cpu_usec: time * 500, sampled_at_unix_ms: time }];
    });
    render(AppTable, { apps: [{ id: 'a1', name: 'web', runtime: 'native' }] });
    await vi.advanceTimersByTimeAsync(5100);
    expect(screen.getByText('50%')).toBeTruthy();
  });
});
