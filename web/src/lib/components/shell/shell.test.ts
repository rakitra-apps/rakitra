import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { t } from '../../i18n/index.ts';
import { places } from '../../places.svelte.ts';
import { reauth } from '../../reauth.svelte.ts';
import { session } from '../../session.svelte.ts';
import { theme } from '../../theme.svelte.ts';
import { failure, requests, serve, stubDialog, text } from '../testing.ts';
import Palette from './Palette.svelte';
import ReauthDialog from './ReauthDialog.svelte';
import Shell from './Shell.svelte';
import SignIn from './SignIn.svelte';

const goto = vi.hoisted(() => vi.fn());
const page = vi.hoisted(() => ({ url: new URL('http://localhost/projects/p1') }));
vi.mock('$app/navigation', () => ({ goto }));
vi.mock('$app/state', () => ({ page }));

beforeAll(stubDialog);
beforeEach(() => {
  goto.mockReset();
  session.clear();
});
const withPasskeys = () =>
  vi.stubGlobal('PublicKeyCredential', { parseRequestOptionsFromJSON: () => ({}) });
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const info = { id: 's1', user: { id: 'u1', username: 'owner', role: 'owner' } };
const signed = { session: info, csrf_token: 'csrf' };
const form = (container: Element) => container.querySelector('form') as HTMLFormElement;
const type = (label: string, value: string) =>
  fireEvent.input(screen.getByLabelText(label), { target: { value } });

describe('Palette', () => {
  const run = vi.fn();
  const commands = [{ id: 'a', label: 'Go to Account', run }];

  it('runs the first match on Enter, or the one chosen', async () => {
    const onclose = vi.fn();
    const view = render(Palette, { open: true, commands, onclose });
    await fireEvent.submit(form(view.container));
    await fireEvent.click(screen.getByRole('button', { name: 'Go to Account' }));
    expect(run).toHaveBeenCalledTimes(2);
    expect(onclose).toHaveBeenCalledTimes(2);
    await type(t('palette.input'), 'nothing like it');
    expect(screen.getByRole('status').textContent).toContain(t('palette.empty'));
    await fireEvent.submit(form(view.container));
    expect(run).toHaveBeenCalledTimes(2);
  });
});

describe('SignIn', () => {
  it('asks for the second factor, by code or recovery code', async () => {
    let answer: [number, unknown] = [401, failure('second_factor_required')];
    serve(() => answer);
    const view = render(SignIn);
    await type(t('signIn.username'), 'owner');
    await type(t('signIn.password'), 'password');
    await fireEvent.submit(form(view.container));
    await vi.waitFor(() => expect(screen.getByLabelText(t('signIn.code'))).toBeTruthy());

    answer = [401, failure('sign_in_failed')];
    await type(t('signIn.code'), ' 123456 ');
    await fireEvent.submit(form(view.container));
    await vi.waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
    expect(await requests.at(-1)?.clone().json()).toMatchObject({
      second_factor: { totp: '123456' },
    });

    await fireEvent.click(screen.getByRole('button', { name: t('signIn.useRecovery') }));
    await type(t('signIn.recovery'), 'abcd');
    answer = [200, signed];
    await fireEvent.submit(form(view.container));
    await vi.waitFor(() => expect(session.status).toBe('signed_in'));
    expect(await requests.at(-1)?.clone().json()).toMatchObject({
      second_factor: { recovery_code: 'abcd' },
    });
    await fireEvent.click(screen.getByRole('button', { name: t('signIn.useCode') }));
  });
});

describe('SignIn with a passkey', () => {
  it('signs in with the passkey alone, and says why when that fails', async () => {
    withPasskeys();
    const only = vi.spyOn(session, 'signInWithPasskey').mockResolvedValue('not that one');
    render(SignIn);
    await fireEvent.click(screen.getByRole('button', { name: t('passkey.signIn') }));
    await vi.waitFor(() => expect(screen.getByRole('alert').textContent).toContain('not that one'));
    expect(only).toHaveBeenCalledOnce();
  });

  it('offers the passkey as the second factor', async () => {
    withPasskeys();
    serve(() => [401, failure('second_factor_required')]);
    const second = vi
      .spyOn(session, 'signInWithPasswordAndPasskey')
      .mockResolvedValue({ kind: 'failed', message: 'stopped' });
    const view = render(SignIn);
    await type(t('signIn.username'), 'owner');
    await type(t('signIn.password'), 'password');
    await fireEvent.submit(form(view.container));
    await fireEvent.click(await screen.findByRole('button', { name: t('passkey.use') }));
    await vi.waitFor(() => expect(screen.getByRole('alert').textContent).toContain('stopped'));
    expect(second).toHaveBeenCalledWith('owner', 'password');
  });
});

describe('ReauthDialog', () => {
  it('confirms with a passkey, and stays open when that fails', async () => {
    withPasskeys();
    const passkey = vi.spyOn(session, 'reauthWithPasskey').mockResolvedValueOnce('stopped');
    render(ReauthDialog);
    const asked = reauth.request();
    const use = await screen.findByRole('button', { name: t('passkey.use') });
    await fireEvent.click(use);
    await vi.waitFor(() => expect(screen.getByRole('alert').textContent).toContain('stopped'));
    passkey.mockResolvedValueOnce(null);
    await fireEvent.click(use);
    expect(await asked).toBe(true);
  });

  it('keeps asking after a wrong password and can be cancelled', async () => {
    let answer: [number, unknown] = [401, failure('sign_in_failed')];
    serve(() => answer);
    const view = render(ReauthDialog);
    const first = reauth.request();
    await vi.waitFor(() => expect(screen.getByLabelText(t('signIn.password'))).toBeTruthy());
    await type(t('signIn.password'), 'wrong');
    await fireEvent.submit(form(view.container));
    await vi.waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
    await fireEvent.click(screen.getByRole('button', { name: t('common.cancel') }));
    expect(await first).toBe(false);

    answer = [200, signed];
    for (const [label, value, sent] of [
      [t('reauth.code'), '123456', { totp: '123456' }],
      [t('reauth.recovery'), 'abcd', { recovery_code: 'abcd' }],
    ] as const) {
      const next = reauth.request();
      await vi.waitFor(() => expect(screen.getByLabelText(label)).toBeTruthy());
      await type(t('signIn.password'), 'password');
      await type(label, value);
      await fireEvent.submit(form(view.container));
      expect(await next).toBe(true);
      expect(await requests.at(-1)?.clone().json()).toMatchObject({ second_factor: sent });
    }
  });
});

describe('Shell', () => {
  const server = { id: 's1', name: 'main' };
  const project = { id: 'p1', name: 'shop' };

  function route(path: string): [number, unknown] {
    if (path === '/v1/servers') return [200, { servers: [server] }];
    if (path === '/v1/projects') return [200, { projects: [project] }];
    if (path === '/v1/apps') return [200, { apps: [{ id: 'a1', name: 'web' }] }];
    if (path === '/v1/version') return [200, { version: '1.2.3' }];
    return [204, null];
  }

  async function open(name: string) {
    await fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
    await fireEvent.click(await screen.findByRole('button', { name }));
  }

  it('marks the page, offers the commands and runs them', async () => {
    serve(route);
    render(Shell, { children: text('page body') });
    await vi.waitFor(() =>
      expect(screen.getByText(t('app.version', { version: '1.2.3' }))).toBeTruthy(),
    );
    const current = screen.getByRole('link', { name: new RegExp(t('projects.title')) });
    expect(current.getAttribute('aria-current')).toBe('page');

    await open(t('palette.goTo', { page: t('nav.overview') }));
    expect(goto).toHaveBeenLastCalledWith('/');
    await open(t('palette.openApp', { name: 'web' }));
    expect(goto).toHaveBeenLastCalledWith('/apps/a1');
    await open(t('palette.useServer', { name: 'main' }));
    expect(places.serverId).toBe('s1');
    await open(t('palette.useProject', { name: 'shop' }));
    expect(places.projectId).toBe('p1');
    await open(t('theme.dark'));
    expect(theme.choice).toBe('dark');

    await fireEvent.change(screen.getByLabelText(t('picker.server')), { target: { value: '' } });
    await fireEvent.change(screen.getByLabelText(t('picker.project')), { target: { value: '' } });
    expect([places.serverId, places.projectId]).toEqual(['', '']);

    await fireEvent.click(screen.getByRole('button', { name: t('nav.collapse') }));
    await fireEvent.click(screen.getByRole('button', { name: t('nav.expand') }));

    await fireEvent.keyDown(window, { key: 'x' });
    await fireEvent.keyDown(window, { key: 'K', metaKey: true });
    await fireEvent.keyDown(window, { key: 'K', metaKey: true });
    await fireEvent.click(screen.getByRole('button', { name: new RegExp(t('palette.open')) }));
    await open(t('signOut'));
    await fireEvent.click(screen.getByRole('button', { name: t('signOut') }));
    expect(requests.some((r) => r.method === 'DELETE')).toBe(true);
  });

  it('does without a version', async () => {
    page.url = new URL('http://localhost/');
    vi.stubGlobal('fetch', () => Promise.reject(new TypeError('offline')));
    render(Shell, { children: text('body') });
    await vi.waitFor(() => expect(places.error).toBe(t('error.unreachable')));
  });
});
