<script lang="ts">
  import { formatBytes, formatPercent } from '../format.ts';
  import { t } from '../i18n/index.ts';
  import { poll } from '../poll.ts';
  import { AppUsages } from '../usage.svelte.ts';
  import AppStatus from './AppStatus.svelte';
  import EmptyState from './ui/EmptyState.svelte';

  interface Row {
    id: string;
    name: string;
    runtime: string;
    /** Where it is: its project and environment, when the table mixes them. */
    place?: string;
  }

  let { apps }: { apps: Row[] } = $props();

  const usages = new AppUsages();

  $effect(() => {
    const ids = apps.map((app) => app.id);
    return poll(5000, () => usages.refresh(ids));
  });
</script>

{#if apps.length === 0}
  <EmptyState message={t('apps.empty')} />
{:else}
  <div class="overflow-x-auto">
    <table class="w-full text-left">
      <thead class="bg-muted">
        <tr>
          <th class="p-2">{t('common.name')}</th>
          <th class="p-2">{t('apps.status')}</th>
          <th class="p-2">{t('apps.cpuUsed')}</th>
          <th class="p-2">{t('apps.memoryUsed')}</th>
          <th class="p-2">{t('apps.runtime')}</th>
        </tr>
      </thead>
      <tbody>
        {#each apps as app (app.id)}
          {const usage = $derived(usages.byId[app.id])}
          <tr class="border-b">
            <td class="p-2">
              <a class="text-label underline" href="/apps/{app.id}">{app.name}</a>
              {#if app.place}<span class="text-muted-foreground block">{app.place}</span>{/if}
            </td>
            <td class="p-2"><AppStatus {usage} /></td>
            <td class="p-2">{usage?.cpu != null ? formatPercent(usage.cpu) : ''}</td>
            <td class="p-2">{usage?.measured ? formatBytes(usage.memory_bytes) : ''}</td>
            <td class="p-2">{app.runtime}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
