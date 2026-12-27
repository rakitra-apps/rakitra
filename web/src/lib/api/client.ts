import createClient, { type Middleware } from 'openapi-fetch';
import type { paths } from './schema';

/** Methods that change nothing and so carry no CSRF token. */
const SAFE = new Set(['GET', 'HEAD', 'OPTIONS']);

/** The session's CSRF token, kept in memory only. */
let csrfToken: string | null = null;

export function setCsrfToken(token: string | null): void {
  csrfToken = token;
}

/** Adds the CSRF token to every request that changes something (ADR 0009). */
export const csrf: Middleware = {
  onRequest({ request }) {
    if (csrfToken !== null && !SAFE.has(request.method)) {
      request.headers.set('X-CSRF-Token', csrfToken);
    }
    return request;
  },
};

export const api = createClient<paths>({
  // The panel's own origin; a test has none.
  baseUrl: globalThis.location?.origin ?? 'http://localhost',
  credentials: 'same-origin',
  // Looked up at each call, so that a test can replace it.
  fetch: (request) => globalThis.fetch(request),
});

api.use(csrf);
