import { afterEach, describe, expect, it, vi } from 'vitest';
import { formatPercent } from './format.ts';

const broken = () => {
  throw new Error('storage is turned off');
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe('with storage turned off', () => {
  it('still chooses a theme and a server', async () => {
    vi.stubGlobal('localStorage', { getItem: broken, setItem: broken, removeItem: broken });
    vi.resetModules();
    const { theme } = await import('./theme.svelte.ts');
    const { places } = await import('./places.svelte.ts');
    expect(theme.choice).toBe('system');
    theme.set('light');
    expect(theme.choice).toBe('light');
    places.chooseServer('s1');
    expect(places.serverId).toBe('s1');
  });

  it('starts from the saved theme', async () => {
    vi.stubGlobal('localStorage', { getItem: () => 'dark', setItem: broken, removeItem: broken });
    vi.resetModules();
    expect((await import('./theme.svelte.ts')).theme.choice).toBe('dark');
  });
});

describe('formatPercent', () => {
  it('writes a fraction as a percentage', () => {
    expect(formatPercent(0.125)).toContain('12.5');
  });
});

describe('answers that leave something out', () => {
  it('changes without data and fails a list without the server', async () => {
    const { Resource } = await import('./resource.svelte.ts');
    const done = vi.fn();
    const resource = new Resource(async () => ({}));
    expect(await resource.change(async () => ({}), done)).toBe(true);
    expect(done).not.toHaveBeenCalled();

    vi.stubGlobal('fetch', () => Promise.reject(new TypeError('offline')));
    const { session } = await import('./session.svelte.ts');
    expect(await session.reauth('password')).toBeTruthy();
    const { places } = await import('./places.svelte.ts');
    await places.load();
    expect(places.error).toBeTruthy();
    expect(places.servers).toEqual([]);
  });

  it('keeps a session without a CSRF token', async () => {
    vi.stubGlobal('fetch', async () => Response.json({ session: { id: 's' } }));
    const { session } = await import('./session.svelte.ts');
    await session.load();
    expect(session.status).toBe('signed_in');
  });

  it('polls without a document', async () => {
    const { poll } = await import('./poll.ts');
    vi.stubGlobal('document', undefined);
    const work = vi.fn().mockResolvedValue(undefined);
    poll(1, work)();
    expect(work).toHaveBeenCalledTimes(1);
  });
});
