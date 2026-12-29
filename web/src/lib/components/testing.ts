/** What the component tests share: a stubbed server and the dialog jsdom lacks. */
import { createRawSnippet } from 'svelte';
import { vi } from 'vitest';

export const requests: Request[] = [];

/** Answers each request with what `route` says for its path: `[status, body]`. */
export function serve(route: (path: string, request: Request) => [number, unknown]): void {
  requests.length = 0;
  vi.stubGlobal('fetch', async (request: Request) => {
    requests.push(request);
    const [status, body] = route(new URL(request.url).pathname, request);
    return new Response(body === null ? null : JSON.stringify(body), {
      status,
      headers: { 'content-type': 'application/json' },
    });
  });
}

export const failure = (code: string) => ({ error: { code, message: `${code} happened` } });

export function stubDialog(): void {
  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    this.open = true;
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    this.open = false;
    this.dispatchEvent(new Event('close'));
  };
}

export const text = (content: string) =>
  createRawSnippet(() => ({ render: () => `<span>${content}</span>` }));
