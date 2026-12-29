import { afterEach, describe, expect, it, vi } from 'vitest';
import { failure, serve } from './components/testing.ts';
import { provideApp, useApp } from './appContext.ts';
import { readTail, MAX_EVENTS } from './audit.ts';
import { Inventory } from './inventory.svelte.ts';
import { poll } from './poll.ts';
import { AppUsages } from './usage.svelte.ts';

const context = vi.hoisted(() => new Map<unknown, unknown>());
vi.mock('svelte', async (original) => ({
  ...(await original<object>()),
  setContext: (key: unknown, value: unknown) => context.set(key, value),
  getContext: (key: unknown) => context.get(key),
}));

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('app context', () => {
  it('gives a page the app its layout provided', () => {
    const value = { app: { name: 'web' }, set: () => {} } as unknown as Parameters<
      typeof provideApp
    >[0];
    provideApp(value);
    expect(useApp()).toBe(value);
  });
});

describe('AppUsages', () => {
  it('keeps the last value of an app that stops answering', async () => {
    let ok = true;
    serve(() => (ok ? [200, { cpu_usec: 1, sampled_at_unix_ms: 1 }] : [500, failure('internal')]));
    const usages = new AppUsages();
    await usages.refresh(['a1']);
    ok = false;
    await usages.refresh(['a1']);
    expect(usages.byId['a1']?.cpu).toBeNull();
  });
});

describe('Inventory', () => {
  it('adds a page at a time and keeps what it has on a failure', async () => {
    let answer: [number, unknown] = [200, { items: [{ name: 'a' }], next: 1 }];
    serve(() => answer);
    const list = new Inventory('s1', 'docker', 'images');
    await list.more();
    await list.load();
    answer = [500, failure('internal')];
    await list.more();
    expect(list.error).toBe('internal happened');
    answer = [200, { items: [{ name: 'b' }], next: null }];
    await list.more();
    expect(list.data?.items).toHaveLength(2);
    await list.more();
    expect(list.data?.items).toHaveLength(2);
  });
});

describe('readTail', () => {
  const events = (from: number, count: number) =>
    Array.from({ length: count }, (_, i) => ({ seq: from + i }));

  it('reads every page and keeps the newest', async () => {
    const pages = [events(1, 1000), events(1001, 3)];
    serve(() => [200, { events: pages.shift() }]);
    const tail = await readTail();
    expect(tail.data?.cut).toBe(true);
    expect(tail.data?.events).toHaveLength(MAX_EVENTS);
    expect(tail.data?.events.at(-1)?.seq).toBe(1003);
  });

  it('takes an empty log and gives back a failure', async () => {
    serve(() => [200, { events: [] }]);
    expect((await readTail()).data).toEqual({ events: [], cut: false });
    serve(() => [403, failure('forbidden')]);
    expect((await readTail()).error).toEqual(failure('forbidden'));
  });
});

describe('poll on a hidden page', () => {
  it('asks once and then waits to be seen', async () => {
    vi.useFakeTimers();
    const state = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    const work = vi.fn().mockResolvedValue(undefined);
    const stop = poll(10, work);
    await vi.advanceTimersByTimeAsync(50);
    expect(work).toHaveBeenCalledTimes(1);
    stop();
    state.mockRestore();
  });
});
