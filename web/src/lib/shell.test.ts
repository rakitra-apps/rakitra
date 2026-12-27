import { beforeEach, describe, expect, it, vi } from 'vitest';
import { errorText, settle } from './api/errors.ts';
import { matching } from './commands.ts';
import { places } from './places.svelte.ts';
import { theme } from './theme.svelte.ts';

const run = () => {};
const commands = [
  { id: 'a', label: 'Go to Account', run },
  { id: 'b', label: 'Show project Shop', run },
];

describe('matching', () => {
  it('keeps the commands that hold every word', () => {
    expect(matching(commands, '')).toHaveLength(2);
    expect(matching(commands, 'account GO').map((c) => c.id)).toEqual(['a']);
    expect(matching(commands, 'account shop')).toEqual([]);
  });
});

describe('errors', () => {
  it('shows the server message, or says the server is unreachable', () => {
    expect(errorText({ error: { code: 'conflict', message: 'taken' } })).toBe('taken');
    expect(errorText({ error: { code: 'internal', message: '' } })).toBe('Something went wrong.');
    expect(errorText('<html>bad gateway</html>')).toBe('The server cannot be reached.');
  });

  it('settles a call that never got an answer', async () => {
    expect(await settle(Promise.reject(new TypeError('offline')))).toEqual({
      data: undefined,
      error: 'The server cannot be reached.',
    });
  });
});

describe('places', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', async (request: Request) =>
      Response.json(
        new URL(request.url).pathname === '/v1/servers'
          ? { servers: [{ id: 's1', name: 'main' }] }
          : { projects: [] },
      ),
    );
  });

  it('forgets a choice that is gone and keeps one that is there', async () => {
    places.chooseServer('s1');
    places.chooseProject('gone');
    await places.load();
    expect(places.serverId).toBe('s1');
    expect(places.projectId).toBe('');
  });
});

describe('theme', () => {
  it('applies and remembers the choice', () => {
    theme.set('dark');
    expect(document.documentElement.classList.contains('dark')).toBe(true);
    expect(localStorage.getItem('theme')).toBe('dark');
    theme.set('system');
    expect(localStorage.getItem('theme')).toBeNull();
  });
});
