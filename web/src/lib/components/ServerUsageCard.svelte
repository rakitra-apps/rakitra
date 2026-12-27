<script lang="ts">
  import { api } from '../api/client.ts';
  import { settle } from '../api/errors.ts';
  import type { components } from '../api/schema.d.ts';
  import { formatBytes } from '../format.ts';
  import { t } from '../i18n/index.ts';
  import { poll } from '../poll.ts';
  import Alert from './ui/Alert.svelte';
  import Card from './ui/Card.svelte';

  let { server }: { server: { id: string; name: string } } = $props();

  let usage = $state<components['schemas']['ServerUsage'] | null>(null);
  let error = $state<string | null>(null);

  $effect(() => {
    const id = server.id;
    return poll(5000, async () => {
      const answer = await settle(api.GET('/v1/servers/{id}/usage', { params: { path: { id } } }));
      error = answer.error;
      usage = answer.data ?? null;
    });
  });

  const meters = $derived(
    usage
      ? [
          {
            label: t('servers.memory'),
            used: usage.memory_total_bytes - usage.memory_available_bytes,
            total: usage.memory_total_bytes,
          },
          {
            label: t('servers.disk'),
            used: usage.disk_total_bytes - usage.disk_free_bytes,
            total: usage.disk_total_bytes,
          },
        ]
      : [],
  );
</script>

<Card title={server.name}>
  <Alert message={error} />
  {#if usage}
    {#each meters as meter (meter.label)}
      {const text = $derived(
        t('servers.used', {
          used: formatBytes(meter.used),
          total: formatBytes(meter.total),
        }),
      )}
      <label class="flex flex-col gap-1">
        <span class="flex justify-between gap-2">
          <span class="text-label">{meter.label}</span>
          <span class="text-muted-foreground">{text}</span>
        </span>
        <progress class="accent-foreground h-2 w-full" value={meter.used} max={meter.total || 1}
        ></progress>
      </label>
    {/each}
    <dl class="grid grid-cols-2 gap-2">
      <dt class="text-muted-foreground">{t('servers.load')}</dt>
      <dd class="text-mono font-mono">
        {[usage.load_1m_milli, usage.load_5m_milli, usage.load_15m_milli]
          .map((load) => (load / 1000).toFixed(2))
          .join(' / ')}
      </dd>
      <dt class="text-muted-foreground">{t('servers.processors', { count: usage.cpus })}</dt>
      <dd>
        {t('servers.uptime', {
          days: Math.floor(usage.uptime_secs / 86400),
          hours: Math.floor((usage.uptime_secs % 86400) / 3600),
        })}
      </dd>
    </dl>
  {:else if !error}
    <p role="status">{t('common.loading')}</p>
  {/if}
</Card>
