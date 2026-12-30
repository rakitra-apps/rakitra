import { beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from './api/client.ts';
import { reauth, sudo } from './reauth.svelte.ts';
import { session } from './session.svelte.ts';

const info = {
  id: 's1',
  user: { id: 'u1', username: 'owner', role: 'owner' },
  source: '127.0.0.1',
  user_agent: null,
  created_at_unix_ms: 0,
  last_seen_at_unix_ms: 0,
  expires_at_unix_ms: 0,
  sudo_until_unix_ms: null,
};

const requests: Request[] = [];

/** Answers each request in turn; the last answer stays. */
function answer(...answers: [number, unknown][]) {
  vi.stubGlobal('fetch', async (request: Request) => {
    requests.push(request);
    const [status, body] = (answers.length > 1 ? answers.shift() : answers[0]) ?? [500, null];
    return new Response(body === null ? null : JSON.stringify(body), {
      status,
      headers: { 'content-type': 'application/json' },
    });
  });
}

const error = (code: string) => ({ error: { code, message: `${code} happened` } });
const signed = { session: info, token: null, csrf_token: 'csrf' };

beforeEach(() => {
  requests.length = 0;
  session.clear();
});

describe('session', () => {
  it('is signed out when the server holds no session', async () => {
    answer([401, error('unauthorized')]);
    await session.load();
    expect(session.status).toBe('signed_out');
  });

  it('is unreachable when the server fails or does not answer', async () => {
    answer([500, error('internal')]);
    await session.load();
    expect(session.status).toBe('unreachable');
    vi.stubGlobal('fetch', () => Promise.reject(new TypeError('offline')));
    await session.load();
    expect(session.status).toBe('unreachable');
    expect(await session.signIn('a', 'b')).toEqual({
      kind: 'failed',
      message: 'The server cannot be reached.',
    });
  });

  it('asks for the second factor, then signs in and sends the CSRF token', async () => {
    answer([401, error('second_factor_required')], [200, signed], [204, null]);
    expect(await session.signIn('owner', 'password')).toEqual({ kind: 'second_factor' });
    expect(await session.signIn('owner', 'password', { totp: '123456' })).toEqual({
      kind: 'signed_in',
    });
    expect(await requests[1]?.clone().json()).toMatchObject({
      transport: 'cookie',
      second_factor: { totp: '123456' },
    });
    await session.signOut();
    expect(requests[2]?.headers.get('X-CSRF-Token')).toBe('csrf');
    expect(session.status).toBe('signed_out');
  });

  it('keeps the session when a wrong password is refused', async () => {
    answer([200, signed], [401, error('sign_in_failed')]);
    await session.signIn('owner', 'password');
    expect(await session.reauth('wrong')).toBe('The username, password or code is wrong.');
    expect(session.status).toBe('signed_in');
  });

  it('notices a session that has ended', async () => {
    answer([200, signed], [401, error('unauthorized')]);
    await session.signIn('owner', 'password');
    await api.GET('/v1/servers');
    expect(session.status).toBe('signed_out');
  });
});

describe('a passkey', () => {
  const challenge = { ceremony: 'c1', options: { publicKey: {} } };

  function authenticator() {
    vi.stubGlobal('PublicKeyCredential', { parseRequestOptionsFromJSON: () => ({}) });
    vi.stubGlobal('navigator', { credentials: { get: async () => ({ toJSON: () => ({}) }) } });
  }

  const ways = [
    () => session.signInWithPasskey(),
    () => session.reauthWithPasskey(),
    async () => {
      const outcome = await session.signInWithPasswordAndPasskey('a', 'b');
      return outcome.kind === 'failed' ? outcome.message : null;
    },
  ];

  it('says why when the server refuses it or does not answer', async () => {
    for (const way of ways) {
      authenticator();
      answer([429, error('conflict')]);
      expect(await way()).toBe('conflict happened');
      answer([200, challenge], [401, error('conflict')]);
      expect(await way()).toBe('conflict happened');
      vi.stubGlobal('fetch', () => Promise.reject(new TypeError('offline')));
      expect(await way()).toBe('The server cannot be reached.');
    }
  });
});

describe('sudo', () => {
  it('sends the change again once the password is given', async () => {
    const call = vi
      .fn<() => Promise<{ error?: unknown }>>()
      .mockResolvedValueOnce({ error: error('reauth_required') })
      .mockResolvedValueOnce({});
    const sent = sudo(call);
    await vi.waitFor(() => expect(reauth.open).toBe(true));
    reauth.finish(true);
    expect(await sent).toEqual({});
    expect(call).toHaveBeenCalledTimes(2);
  });

  it('gives back the refusal when the user cancels', async () => {
    const refusal = { error: error('reauth_required') };
    const sent = sudo(async () => refusal);
    await vi.waitFor(() => expect(reauth.open).toBe(true));
    reauth.finish(false);
    expect(await sent).toBe(refusal);
    expect(reauth.open).toBe(false);
  });
});
