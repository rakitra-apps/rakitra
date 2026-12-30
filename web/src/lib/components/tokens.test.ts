import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import ApiTokens from '../../routes/account/ApiTokens.svelte';
import { t } from '../i18n/index.ts';
import { places } from '../places.svelte.ts';
import { requests, serve, stubDialog } from './testing.ts';

beforeAll(stubDialog);
afterEach(() => {
  cleanup();
  places.projects = [];
  vi.unstubAllGlobals();
});

const info = {
  id: 't1',
  name: 'ci',
  project_id: 'p1',
  access: 'read',
  created_at_unix_ms: 0,
  expires_at_unix_ms: 1,
  last_used_at_unix_ms: null,
};

describe('ApiTokens', () => {
  it('makes a token, shows it once and revokes it', async () => {
    places.projects = [{ id: 'p1', name: 'shop' }] as typeof places.projects;
    serve((_, request) => {
      if (request.method === 'GET') return [200, { tokens: [info] }];
      if (request.method === 'POST') return [201, { token: 'rkt_secret', info }];
      return [204, null];
    });
    render(ApiTokens);
    await vi.waitFor(() => expect(screen.getByText('ci')).toBeTruthy());

    await fireEvent.input(screen.getByLabelText(t('tokens.name')), { target: { value: 'ci' } });
    await fireEvent.click(screen.getByRole('button', { name: t('tokens.add') }));
    await vi.waitFor(() => expect(screen.getByRole('status')).toBeTruthy());
    const sent = requests.find((r) => r.method === 'POST');
    expect(await sent?.clone().json()).toEqual({
      name: 'ci',
      project_id: 'p1',
      access: 'read',
      expires_in_days: 90,
    });

    await fireEvent.click(screen.getByRole('button', { name: t('tokens.revoke') }));
    const buttons = screen.getAllByRole('button', { name: t('tokens.revoke') });
    await fireEvent.click(buttons.at(-1) as HTMLElement);
    await vi.waitFor(() => expect(requests.some((r) => r.method === 'DELETE')).toBe(true));
  });
});
