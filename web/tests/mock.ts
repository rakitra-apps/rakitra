import type { Page, Route } from '@playwright/test';

export const session = {
  id: 's1',
  user: { id: 'u1', username: 'owner', role: 'owner' },
  source: '127.0.0.1',
  user_agent: 'test',
  created_at_unix_ms: 0,
  last_seen_at_unix_ms: 0,
  expires_at_unix_ms: 0,
  sudo_until_unix_ms: null,
};

/** Answers /v1: `answers` by path, over those of a signed-in owner. */
export async function serve(page: Page, answers: Record<string, unknown> = {}) {
  const all: Record<string, unknown> = {
    '/v1/session': { session, csrf_token: 'csrf' },
    '/v1/version': { version: '0.0.0', api: 1, ipc: 1, schema: 1 },
    '/v1/servers': { servers: [] },
    '/v1/projects': { projects: [] },
    '/v1/dns-providers': { providers: [] },
    '/v1/audit': { events: [] },
    '/v1/databases': { databases: [] },
    '/v1/backups': { backups: [] },
    '/v1/backup-storage': {},
    '/v1/backup-schedule': {},
    '/v1/panel': { mode: 'private', domain: null, pending: null },
    '/v1/account/sessions': { current: 's1', sessions: [session] },
    ...answers,
  };
  await page.route('**/v1/**', (route: Route) => {
    const path = new URL(route.request().url()).pathname;
    return path in all
      ? route.fulfill({ json: all[path] })
      : route.fulfill({
          status: 404,
          json: { error: { code: 'not_found', message: 'not found' } },
        });
  });
}

export async function signedOut(page: Page) {
  await page.route('**/v1/**', (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: 'unauthorized', message: 'sign in' } },
    }),
  );
}
