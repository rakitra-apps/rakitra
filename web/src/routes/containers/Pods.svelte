<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import TextArea from '#lib/components/ui/TextArea.svelte';
  import { InvalidLine, lines, port } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Inventory } from '#lib/inventory.svelte.ts';

  let { server }: { server: string } = $props();

  // The page makes this component anew for another server.
  // svelte-ignore state_referenced_locally
  const list = new Inventory(server, 'podman', 'pods');

  let name = $state('');
  let ports = $state('');
  let removing = $state<string | null>(null);

  onMount(list.load);

  async function create(event: SubmitEvent) {
    event.preventDefault();
    let published;
    try {
      published = lines(ports).map(port);
    } catch (failure) {
      if (!(failure instanceof InvalidLine)) throw failure;
      list.error = t('docker.invalidLine', { line: failure.line });
      return;
    }
    const made = await list.change(() =>
      api.POST('/v1/servers/{id}/pods', {
        params: { path: { id: server } },
        body: { name: name.trim(), ports: published },
      }),
    );
    if (made) name = ports = '';
  }

  function act(pod: string, action: 'start' | 'stop' | 'restart') {
    void list.change(() =>
      api.POST('/v1/servers/{id}/pods/{name}/actions', {
        params: { path: { id: server, name: pod } },
        body: { action },
      }),
    );
  }

  function remove() {
    const pod = removing;
    removing = null;
    if (pod === null) return;
    void list.change(() =>
      api.DELETE('/v1/servers/{id}/pods/{name}', {
        params: { path: { id: server, name: pod } },
      }),
    );
  }
</script>

<Alert message={list.error} />
<ul class="flex flex-col gap-2">
  {#each list.data?.items ?? [] as item (item.type === 'pod' ? item.id : '')}
    {#if item.type === 'pod'}
      <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
        <span>
          <span class="text-label">{item.name}</span>
          <span class="text-muted-foreground block">{item.status} · {item.containers}</span>
        </span>
        <span class="flex flex-wrap gap-2">
          <Button onclick={() => act(item.name, 'start')}>{t('docker.start')}</Button>
          <Button onclick={() => act(item.name, 'stop')}>{t('docker.stop')}</Button>
          <Button onclick={() => act(item.name, 'restart')}>{t('docker.restartNow')}</Button>
          <Button variant="destructive" onclick={() => (removing = item.name)}>
            {t('common.remove')}
          </Button>
        </span>
      </li>
    {/if}
  {:else}
    <li><EmptyState message={t('docker.empty')} /></li>
  {/each}
</ul>
{#if list.data?.next}
  <Button onclick={list.more}>{t('docker.more')}</Button>
{/if}
<form class="flex max-w-md flex-col gap-4" onsubmit={create}>
  <h2 class="text-section">{t('docker.newPod')}</h2>
  <Field label={t('common.name')} bind:value={name} autocomplete="off" required />
  <TextArea label={t('docker.ports')} bind:value={ports} />
  <div>
    <Button type="submit" variant="default" disabled={list.busy}>{t('docker.create')}</Button>
  </div>
</form>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('docker.removeConfirm', { name: removing ?? '' })}
  action={t('common.remove')}
  name={removing ?? ''}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
