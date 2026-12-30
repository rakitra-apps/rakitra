import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPasskey, passkeysSupported, usePasskey } from './passkey.ts';
import { session } from './session.svelte.ts';
import { failure, requests, serve } from './components/testing.ts';

const json = { id: 'credential' };
const options = { publicKey: { challenge: 'abc' } } as unknown as Parameters<typeof usePasskey>[0];

/** A browser whose authenticator answers with what `answer` gives. */
function browser(answer: () => Promise<unknown>) {
  vi.stubGlobal('PublicKeyCredential', {
    parseCreationOptionsFromJSON: (given: unknown) => given,
    parseRequestOptionsFromJSON: (given: unknown) => given,
  });
  vi.stubGlobal('navigator', { credentials: { create: answer, get: answer } });
}

const agrees = () => browser(async () => ({ toJSON: () => json }));

afterEach(() => vi.unstubAllGlobals());

describe('passkey', () => {
  it('is unsupported without the browser API', () => {
    vi.stubGlobal('PublicKeyCredential', undefined);
    expect(passkeysSupported()).toBe(false);
  });

  it('answers with the credential as JSON', async () => {
    agrees();
    expect(passkeysSupported()).toBe(true);
    expect(await createPasskey(options)).toEqual(json);
    expect(await usePasskey(options)).toEqual(json);
  });

  it('is nothing when the user stops it or no credential comes', async () => {
    browser(async () => {
      throw new DOMException('stopped', 'NotAllowedError');
    });
    expect(await createPasskey(options)).toBeNull();
    browser(async () => null);
    expect(await usePasskey(options)).toBeNull();
  });
});

describe('session with a passkey', () => {
  const challenge: [number, unknown] = [200, { ceremony: 'c1', options }];
  const info = { id: 's1', user: { id: 'u1', username: 'owner', role: 'owner' } };
  const signed: [number, unknown] = [200, { session: info, csrf_token: 'csrf' }];

  it('signs in and opens sudo mode with the signed challenge', async () => {
    agrees();
    serve((path) => (path.endsWith('passkey-challenge') ? challenge : signed));

    expect(await session.signInWithPasskey()).toBeNull();
    expect(session.status).toBe('signed_in');
    expect(await requests.at(-1)?.clone().json()).toEqual({
      ceremony: 'c1',
      credential: json,
      transport: 'cookie',
    });
    expect(await session.reauthWithPasskey()).toBeNull();
    expect((await session.signInWithPasswordAndPasskey('owner', 'password')).kind).toBe(
      'signed_in',
    );
    expect(await requests.at(-1)?.clone().json()).toMatchObject({
      second_factor: { passkey: { ceremony: 'c1', credential: json } },
    });
  });

  it('says why when the server refuses or the passkey is not used', async () => {
    agrees();
    serve(() => [401, failure('sign_in_failed')]);
    expect(await session.signInWithPasskey()).not.toBeNull();
    expect(await session.reauthWithPasskey()).not.toBeNull();
    expect((await session.signInWithPasswordAndPasskey('owner', 'x')).kind).toBe('failed');

    browser(async () => null);
    serve(() => challenge);
    expect(await session.signInWithPasskey()).not.toBeNull();
  });
});
