<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import LogViewer from '#lib/components/ui/LogViewer.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { t, type MessageKey } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  type Action = components['schemas']['ServiceActionName'];
  type Service = components['schemas']['ServiceEntry'];

  const ACTIONS: { action: Action; label: MessageKey }[] = [
    { action: 'start', label: 'docker.start' },
    { action: 'stop', label: 'docker.stop' },
    { action: 'restart', label: 'docker.restartNow' },
    { action: 'enable', label: 'services.enable' },
    { action: 'disable', label: 'services.disable' },
  ];

  let { server }: { server: string } = $props();

  let offset = $state(0);
  const list = new Resource(() =>
    api.GET('/v1/servers/{id}/services', {
      params: { path: { id: server }, query: offset ? { offset: String(offset) } : {} },
    }),
  );

  let asking = $state<{ name: string; action: Action; label: MessageKey } | null>(null);
  let shown = $state('');
  let lines = $state<string[]>([]);

  onMount(list.load);

  function turn(to: number) {
    offset = to;
    void list.load();
  }

  async function logs(service: Service) {
    const answer = await settle(
      api.GET('/v1/servers/{id}/services/{name}/logs', {
        params: { path: { id: server, name: service.name }, query: { lines: '200' } },
      }),
    );
    list.error = answer.error;
    shown = answer.data ? service.name : '';
    lines =
      answer.data?.entries.map(
        (entry) => `${new Date(entry.time_unix_us / 1000).toISOString()} ${entry.message}`,
      ) ?? [];
  }

  function act() {
    const what = asking;
    asking = null;
    if (what === null) return;
    void list.change(() =>
      api.POST('/v1/servers/{id}/services/{name}/actions', {
        params: { path: { id: server, name: what.name } },
        body: { action: what.action },
      }),
    );
  }

  const question = $derived(
    asking ? t('services.confirm', { action: t(asking.label), name: asking.name }) : '',
  );
</script>

<Alert message={list.error} />
<ul class="flex flex-col gap-2">
  {#each list.data?.services ?? [] as service (service.name)}
    <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
      <span>
        <span class="text-label break-all">{service.name}</span>
        <span class="text-muted-foreground block">
          {t('services.boot', { boot: service.boot })}
          {#if service.protected}
            · {t('services.protected')}
          {/if}
        </span>
      </span>
      <StatusBadge
        status={service.state === 'active'
          ? 'online'
          : service.state === 'failed'
            ? 'offline'
            : 'info'}
        label={service.state}
      />
      <span class="flex flex-wrap gap-2">
        {#each ACTIONS as { action, label } (action)}
          <Button
            variant="ghost"
            disabled={list.busy}
            onclick={() => (asking = { name: service.name, action, label })}
          >
            {t(label)}
          </Button>
        {/each}
        <Button onclick={() => logs(service)}>{t('logs.title')}</Button>
      </span>
    </li>
    {#if shown === service.name}
      <li><LogViewer {lines} label={t('logs.title')} /></li>
    {/if}
  {:else}
    <li><EmptyState message={t('docker.empty')} /></li>
  {/each}
</ul>
<div class="flex gap-2">
  {#if offset > 0}
    <Button onclick={() => turn(0)}>{t('services.title')}</Button>
  {/if}
  {#if list.data?.next}
    <Button onclick={() => turn(list.data?.next ?? 0)}>{t('docker.more')}</Button>
  {/if}
</div>

<ConfirmDialog
  open={asking !== null}
  title={question}
  description={question}
  action={asking ? t(asking.label) : ''}
  onconfirm={act}
  onclose={() => (asking = null)}
/>
