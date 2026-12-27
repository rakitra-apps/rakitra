import { beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from './api/client.ts';
import { MAX_EVENTS, readTail } from './audit.ts';

const events = (from: number, count: number) =>
  Array.from({ length: count }, (_, i) => ({ seq: from + i }));

describe('readTail', () => {
  beforeEach(() => vi.restoreAllMocks());

  it('reads every page and keeps the newest events', async () => {
    const get = vi.spyOn(api, 'GET');
    get.mockResolvedValueOnce({ data: { events: events(1, 1000) } } as never);
    get.mockResolvedValueOnce({ data: { events: events(1001, 3) } } as never);

    const { data } = await readTail();

    expect(get).toHaveBeenCalledTimes(2);
    expect(data?.events).toHaveLength(MAX_EVENTS);
    expect(data?.events.at(-1)?.seq).toBe(1003);
    expect(data?.cut).toBe(true);
  });

  it('gives an empty log as it is, and passes a failure on', async () => {
    const get = vi.spyOn(api, 'GET');
    get.mockResolvedValueOnce({ data: { events: [] } } as never);
    expect((await readTail()).data).toEqual({ events: [], cut: false });

    get.mockResolvedValueOnce({ error: 'refused' } as never);
    expect((await readTail()).error).toBe('refused');
  });
});
