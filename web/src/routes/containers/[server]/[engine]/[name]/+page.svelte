<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import LogViewer from '#lib/components/ui/LogViewer.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const { server = '', engine = '', name = '' } = page.params;
  const path = { params: { path: { id: server, engine, name } } };
  const container = new Resource(() =>
    api.GET('/v1/servers/{id}/containers/{engine}/{name}', path),
  );
  const usage = new Resource(() =>
    api.GET('/v1/servers/{id}/containers/{engine}/{name}/usage', path),
  );

  let lines = $state<string[]>([]);
  let logError = $state<string | null>(null);
  let removing = $state(false);

  async function loadLogs() {
    const answer = await settle(
      api.GET('/v1/servers/{id}/containers/{engine}/{name}/logs', {
        params: { path: path.params.path, query: { lines: '200' } },
      }),
    );
    logError = answer.error;
    lines =
      answer.data?.entries.map(
        (entry) => `${new Date(entry.time_unix_us / 1000).toISOString()} ${entry.message}`,
      ) ?? [];
  }

  onMount(() => {
    void container.load();
    void usage.load();
    void loadLogs();
  });

  function act(action: 'start' | 'stop' | 'restart') {
    void container.change(() =>
      api.POST('/v1/servers/{id}/containers/{engine}/{name}/actions', {
        ...path,
        body: { action },
      }),
    );
  }

  async function remove() {
    removing = false;
    const answer = await settle(api.DELETE('/v1/servers/{id}/containers/{engine}/{name}', path));
    container.error = answer.error;
    if (answer.error === null) await goto(resolve('/containers'));
  }
</script>

<h1 class="text-title break-all">{name}</h1>
<Alert message={container.error} />
{#if container.data}
  {const info = $derived(container.data)}
  <div class="flex flex-wrap gap-2">
    <Button onclick={() => act('start')} disabled={container.busy}>{t('docker.start')}</Button>
    <Button onclick={() => act('stop')} disabled={container.busy}>{t('docker.stop')}</Button>
    <Button onclick={() => act('restart')} disabled={container.busy}>
      {t('docker.restartNow')}
    </Button>
    <Button variant="destructive" onclick={() => (removing = true)}>{t('common.remove')}</Button>
    <a
      class="underline"
      href={resolve('/containers/[server]/[engine]/[name]/terminal', { server, engine, name })}
    >
      {t('terminal.open')}
    </a>
  </div>
  <Card title={t('docker.state')}>
    <dl class="grid grid-cols-1 gap-2 sm:grid-cols-2">
      {#each [[t('docker.state'), info.state], [t('docker.image'), info.image], [t('docker.restart'), info.restart_policy], [t('docker.ports'), info.ports.join(', ')], [t('docker.network'), info.networks.join(', ')], [t('docker.mounts'), info.mounts.join(', ')], [t('docker.envNames'), info.env_names.join(', ')], [t('docker.hostAccess'), info.host_access.join(', ')]] as [label, value] (label)}
        <div>
          <dt class="text-muted-foreground">{label}</dt>
          <dd class="break-all">{value}</dd>
        </div>
      {/each}
    </dl>
  </Card>
{/if}
{#if usage.data}
  {const used = $derived(usage.data)}
  <Card title={t('docker.containerUsage')}>
    <dl class="grid grid-cols-2 gap-2 sm:grid-cols-3">
      {#each [[t('docker.cpu'), used.cpu], [t('docker.memoryUse'), used.memory], [t('docker.diskIo'), used.disk], [t('docker.networkIo'), used.network], [t('docker.processes'), used.processes]] as [label, value] (label)}
        <div>
          <dt class="text-muted-foreground">{label}</dt>
          <dd>{value}</dd>
        </div>
      {/each}
    </dl>
  </Card>
{/if}
<Alert message={logError} />
<div><Button onclick={loadLogs}>{t('logs.title')}</Button></div>
<LogViewer {lines} label={t('logs.title')} />

<ConfirmDialog
  open={removing}
  title={t('common.remove')}
  description={t('docker.removeConfirm', { name })}
  action={t('common.remove')}
  {name}
  onconfirm={remove}
  onclose={() => (removing = false)}
/>
