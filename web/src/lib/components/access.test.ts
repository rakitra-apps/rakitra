import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import NewUser from '../../routes/users/NewUser.svelte';
import { t } from '../i18n/index.ts';
import Grants from './Grants.svelte';
import { failure, requests, serve, stubDialog } from './testing.ts';

beforeAll(stubDialog);
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const grant = { username: 'ana', role: 'viewer', project_id: 'p1', environment_id: null };
const type = (label: string, value: string) =>
  fireEvent.input(screen.getByLabelText(label), { target: { value } });
const props = { scope: 'projects' as const, id: 'p1', title: 'Access' };

describe('Grants', () => {
  it('lists, gives and removes access', async () => {
    serve((_, request) => [200, request.method === 'GET' ? { grants: [grant] } : grant]);
    render(Grants, props);
    await vi.waitFor(() => expect(screen.getByText('ana')).toBeTruthy());

    await type(t('users.username'), ' budi ');
    await fireEvent.click(screen.getByRole('button', { name: t('access.give') }));
    await vi.waitFor(() => expect(requests.some((r) => r.method === 'PUT')).toBe(true));
    const sent = requests.find((r) => r.method === 'PUT');
    expect(await sent?.clone().json()).toEqual({ username: 'budi', role: 'viewer' });

    await fireEvent.click(screen.getByRole('button', { name: t('access.remove') }));
    const buttons = screen.getAllByRole('button', { name: t('access.remove') });
    await fireEvent.click(buttons.at(-1) as HTMLElement);
    await vi.waitFor(() =>
      expect(requests.some((r) => r.url.endsWith('/v1/projects/p1/grants/ana'))).toBe(true),
    );
  });

  it('shows nothing to a user who may not manage the access', async () => {
    serve(() => [403, failure('forbidden')]);
    const view = render(Grants, { ...props, hideForbidden: true });
    await vi.waitFor(() => expect(view.container.textContent.trim()).toBe(''));
  });

  it('says why when it is asked for and refused', async () => {
    serve(() => [403, failure('forbidden')]);
    render(Grants, props);
    await vi.waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
  });
});

describe('NewUser', () => {
  it('adds a member and clears the form, and keeps it when refused', async () => {
    let answer: [number, unknown] = [409, failure('conflict')];
    serve(() => answer);
    const oncreated = vi.fn();
    render(NewUser, { oncreated });
    await type(t('users.username'), 'ana');
    await type(t('users.newPassword'), 'a long enough password');
    await fireEvent.click(screen.getByRole('button', { name: t('users.add') }));
    await vi.waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
    expect(oncreated).not.toHaveBeenCalled();

    answer = [201, { id: 'u2', username: 'ana', role: 'member' }];
    await fireEvent.click(screen.getByRole('button', { name: t('users.add') }));
    await vi.waitFor(() => expect(oncreated).toHaveBeenCalledOnce());
    expect(await requests.at(-1)?.clone().json()).toMatchObject({ role: 'member' });
  });
});
