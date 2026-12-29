/** A list of an engine, read a page at a time. */
import { api } from './api/client.ts';
import { settle } from './api/errors.ts';
import type { Engine, Entry } from './engine.ts';
import { Resource } from './resource.svelte.ts';

export type Kind = 'containers' | 'pods' | 'images' | 'volumes' | 'networks' | 'disk_use';

export class Inventory extends Resource<{ items: Entry[]; next?: number | null }> {
  readonly #page: (offset: number) => ReturnType<typeof read>;

  constructor(server: string, engine: Engine, kind: Kind) {
    const page = (offset: number) => read(server, engine, kind, offset);
    super(() => page(0));
    this.#page = page;
  }

  more = async (): Promise<void> => {
    const offset = this.data?.next;
    if (!this.data || offset === undefined || offset === null) return;
    const answer = await settle(this.#page(offset));
    this.error = answer.error;
    if (answer.data) {
      this.data = { ...answer.data, items: [...this.data.items, ...answer.data.items] };
    }
  };
}

function read(server: string, source: Engine, kind: Kind, offset: number) {
  return api.GET('/v1/servers/{id}/inventory', {
    params: { path: { id: server }, query: { source, kind, offset: String(offset) } },
  });
}
