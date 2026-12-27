<script lang="ts">
  import { goto } from '$app/navigation';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import { useApp } from '#lib/appContext.ts';
  import AppStatus from '#lib/components/AppStatus.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import { formatBytes, formatPercent, formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import { poll } from '#lib/poll.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import { AppUsages } from '#lib/usage.svelte.ts';
  import ContainerOptions from './ContainerOptions.svelte';

  const context = useApp();
  const app = $derived(context.app);

  const usages = new AppUsages();
  const usage = $derived(usages.byId[app.id]);

  $effect(() => {
    const ids = [app.id];
    return poll(5000, () => usages.refresh(ids));
  });

  let error = $state<string | null>(null);
  let deleting = $state(false);

  const server = $derived(places.servers.find((found) => found.id === app.server_id));

  async function remove() {
    deleting = false;
    ({ error } = await settle(
      sudo(() => api.DELETE('/v1/apps/{id}', { params: { path: { id: app.id } } })),
    ));
    if (error === null) await goto('/');
  }
</script>

<Card title={t('apps.usage')}>
  <div><AppStatus {usage} /></div>
  {#if usage?.measured}
    <dl class="grid grid-cols-2 gap-2">
      <dt class="text-muted-foreground">{t('apps.instances')}</dt>
      <dd>{usage.instances}</dd>
      <dt class="text-muted-foreground">{t('apps.cpuUsed')}</dt>
      <dd>{usage.cpu != null ? formatPercent(usage.cpu) : ''}</dd>
      <dt class="text-muted-foreground">{t('apps.memoryUsed')}</dt>
      <dd>{formatBytes(usage.memory_bytes)}</dd>
    </dl>
  {/if}
</Card>

<Card title={t('apps.details')}>
  <dl class="grid grid-cols-2 gap-2">
    <dt class="text-muted-foreground">{t('apps.id')}</dt>
    <dd class="text-mono font-mono break-all">{app.id}</dd>
    <dt class="text-muted-foreground">{t('apps.server')}</dt>
    <dd>{server?.name ?? app.server_id}</dd>
    <dt class="text-muted-foreground">{t('apps.runtime')}</dt>
    <dd>{app.runtime}</dd>
    {#if app.container?.image}
      <dt class="text-muted-foreground">{t('apps.image')}</dt>
      <dd class="text-mono font-mono break-all">{app.container.image}</dd>
    {/if}
    {#if app.container}
      <dt class="text-muted-foreground">{t('apps.port')}</dt>
      <dd class="text-mono font-mono">{app.container.port}</dd>
    {/if}
    <dt class="text-muted-foreground">{t('apps.memory')}</dt>
    <dd>{app.memory ?? t('apps.unlimited')}</dd>
    <dt class="text-muted-foreground">{t('apps.cpu')}</dt>
    <dd>{app.cpu ?? t('apps.unlimited')}</dd>
    <dt class="text-muted-foreground">{t('apps.created')}</dt>
    <dd>{formatTime(app.created_at_unix_ms)}</dd>
  </dl>
</Card>

{#if app.container}
  <ContainerOptions />
{/if}

<Alert message={error} />
<div>
  <Button variant="destructive" onclick={() => (deleting = true)}>{t('apps.delete')}</Button>
</div>

<ConfirmDialog
  open={deleting}
  title={t('apps.delete')}
  description={t('apps.deleteConfirm', { name: app.name })}
  action={t('apps.delete')}
  name={app.name}
  onconfirm={remove}
  onclose={() => (deleting = false)}
/>
