import { afterEach, describe, expect, it, vi } from 'vitest';
import { api, setCsrfToken } from './client';

function stub() {
  const fetch = vi.fn<(request: Request) => Promise<Response>>(async () =>
    Response.json({ status: 'ok' }),
  );
  vi.stubGlobal('fetch', fetch);
  return () => fetch.mock.calls[0]?.[0].headers.get('X-CSRF-Token');
}

afterEach(() => {
  setCsrfToken(null);
  vi.unstubAllGlobals();
});

describe('the API client', () => {
  it('sends the CSRF token with a change', async () => {
    const sent = stub();
    setCsrfToken('token');
    await api.DELETE('/v1/session');
    expect(sent()).toBe('token');
  });

  it('leaves it off a read', async () => {
    const sent = stub();
    setCsrfToken('token');
    await api.GET('/v1/health');
    expect(sent()).toBeNull();
  });

  it('sends none before a sign-in', async () => {
    const sent = stub();
    await api.DELETE('/v1/session');
    expect(sent()).toBeNull();
  });
});
