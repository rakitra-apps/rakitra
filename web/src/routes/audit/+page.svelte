<script lang="ts">
  import { onMount } from 'svelte';
  import { MAX_EVENTS, readTail } from '#lib/audit.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const log = new Resource(readTail);

  onMount(log.load);
</script>

<h1 class="text-title">{t('audit.title')}</h1>
<Alert message={log.error} />
{#if log.data?.cut}
  <p class="text-muted-foreground">{t('audit.older', { count: MAX_EVENTS })}</p>
{/if}
{#if log.data?.events.length}
  <div class="overflow-x-auto">
    <table class="w-full text-left">
      <thead>
        <tr class="text-label border-b">
          <th class="p-2">{t('audit.time')}</th>
          <th class="p-2">{t('audit.actor')}</th>
          <th class="p-2">{t('audit.action')}</th>
          <th class="p-2">{t('audit.target')}</th>
          <th class="p-2">{t('audit.source')}</th>
        </tr>
      </thead>
      <tbody>
        {#each log.data.events.toReversed() as event (event.id)}
          <tr class="border-b">
            <td class="p-2 whitespace-nowrap">{formatTime(event.at_unix_ms)}</td>
            <td class="p-2">{event.actor}</td>
            <td class="text-mono p-2 font-mono">{event.action}</td>
            <td class="p-2 break-all">{event.target ?? ''}</td>
            <td class="text-mono p-2 font-mono">{event.source}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else if log.data}
  <EmptyState message={t('audit.empty')} />
{/if}
