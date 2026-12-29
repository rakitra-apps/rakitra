<script lang="ts">
  // Rakitra's own secrets and configs. A secret is never read back; a config is.
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import TextArea from '#lib/components/ui/TextArea.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  let { server, kind }: { server: string; kind: 'secrets' | 'configs' } = $props();

  const path = $derived({ params: { path: { id: server } } });
  const items = new Resource(() =>
    kind === 'secrets'
      ? api.GET('/v1/servers/{id}/secrets', path)
      : api.GET('/v1/servers/{id}/configs', path),
  );

  let name = $state('');
  let value = $state('');
  let removing = $state<string | null>(null);

  onMount(items.load);

  async function save(event: SubmitEvent) {
    event.preventDefault();
    const request = { params: { path: { id: server, name: name.trim() } }, body: { value } };
    const saved = await items.change(() =>
      kind === 'secrets'
        ? api.PUT('/v1/servers/{id}/secrets/{name}', request)
        : api.PUT('/v1/servers/{id}/configs/{name}', request),
    );
    if (saved) name = value = '';
  }

  async function edit(of: string) {
    const answer = await settle(
      sudo(() =>
        api.GET('/v1/servers/{id}/configs/{name}', {
          params: { path: { id: server, name: of } },
        }),
      ),
    );
    items.error = answer.error;
    if (answer.data) ({ name, value } = answer.data);
  }

  function remove() {
    const of = removing;
    removing = null;
    if (of === null) return;
    const request = { params: { path: { id: server, name: of } } };
    void items.change(() =>
      kind === 'secrets'
        ? api.DELETE('/v1/servers/{id}/secrets/{name}', request)
        : api.DELETE('/v1/servers/{id}/configs/{name}', request),
    );
  }
</script>

<Alert message={items.error} />
<ul class="flex flex-col gap-2">
  {#each items.data?.items ?? [] as item (item.name)}
    <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
      <span>
        <span class="text-label">{item.name}</span>
        <span class="text-muted-foreground block">{formatTime(item.updated_at_unix_ms)}</span>
      </span>
      <span class="flex gap-2">
        {#if kind === 'configs'}
          <Button onclick={() => edit(item.name)}>{t('common.show')}</Button>
        {/if}
        <Button variant="destructive" onclick={() => (removing = item.name)}>
          {t('common.remove')}
        </Button>
      </span>
    </li>
  {:else}
    <li><EmptyState message={t('docker.empty')} /></li>
  {/each}
</ul>
<form class="flex max-w-md flex-col gap-4" onsubmit={save}>
  <Field label={t('common.name')} bind:value={name} autocomplete="off" required />
  <TextArea label={t('docker.value')} bind:value autocomplete="off" required />
  <div>
    <Button type="submit" variant="default" disabled={items.busy}>{t('docker.save')}</Button>
  </div>
</form>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('docker.removeConfirm', { name: removing ?? '' })}
  action={t('common.remove')}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
