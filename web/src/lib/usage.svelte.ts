/** What apps use now, asked for again and again while a page shows them. */
import { api } from './api/client.ts';
import { settle } from './api/errors.ts';
import type { components } from './api/schema.d.ts';
import { cpuShare } from './format.ts';

export type AppUsage = components['schemas']['AppUsageInfo'] & { cpu: number | null };

export class AppUsages {
  byId = $state<Record<string, AppUsage>>({});

  async refresh(ids: string[]): Promise<void> {
    await Promise.all(
      ids.map(async (id) => {
        const { data } = await settle(api.GET('/v1/apps/{id}/usage', { params: { path: { id } } }));
        if (data) this.byId[id] = { ...data, cpu: cpuShare(this.byId[id], data) };
      }),
    );
  }
}
