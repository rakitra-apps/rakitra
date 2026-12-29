<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const app = useApp().app;
  const path = { params: { path: { id: app.id } } };
  const network = new Resource(() => api.GET('/v1/apps/{id}/connections', path));

  // Apps of the same server can be connected to.
  let targets = $state<components['schemas']['AppInfo'][]>([]);
  let name = $state('');
  let target = $state('');
  let address = $state('');
  let removing = $state<string | null>(null);

  onMount(async () => {
    void network.load();
    const all = await settle(api.GET('/v1/apps'));
    const found = await Promise.all(
      (all.data?.apps ?? [])
        .filter((other) => other.id !== app.id)
        .map((other) => settle(api.GET('/v1/apps/{id}', { params: { path: { id: other.id } } }))),
    );
    targets = found.flatMap((answer) =>
      answer.data && answer.data.server_id === app.server_id ? [answer.data] : [],
    );
  });

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const added = await network.change(() =>
      api.POST('/v1/apps/{id}/connections', {
        ...path,
        body: {
          name: name.trim(),
          ...(target ? { app_id: target } : { address: address.trim() }),
        },
      }),
    );
    if (added) name = address = '';
  }

  function setStrict(strict: boolean) {
    void network.change(() => api.PUT('/v1/apps/{id}/strict', { ...path, body: { strict } }));
  }

  function remove() {
    const of = removing;
    removing = null;
    if (of === null) return;
    void network.change(() =>
      api.DELETE('/v1/apps/{id}/connections/{name}', {
        params: { path: { id: app.id, name: of } },
      }),
    );
  }
</script>

<Card title={t('connections.title')}>
  <p class="text-muted-foreground">{t('connections.description')}</p>
  <Alert message={network.error} />
  <label class="flex items-center gap-2">
    <input
      type="checkbox"
      checked={network.data?.strict ?? false}
      disabled={!network.data || network.busy}
      onchange={(event) => setStrict(event.currentTarget.checked)}
    />
    <span>{t('connections.strict')}</span>
  </label>
  <form class="flex flex-wrap items-end gap-2" onsubmit={add}>
    <Field label={t('common.name')} bind:value={name} required />
    <Select
      label={t('connections.target')}
      value={target}
      options={[
        { value: '', label: t('connections.address') },
        ...targets.map((other) => ({ value: other.id, label: other.name })),
      ]}
      onchange={(chosen) => (target = chosen)}
    />
    {#if !target}
      <Field label={t('connections.addressValue')} bind:value={address} required />
    {/if}
    <Button type="submit" variant="default" disabled={network.busy}>{t('common.add')}</Button>
  </form>
  <ul class="flex flex-col gap-2">
    {#each network.data?.connections ?? [] as connection (connection.name)}
      <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
        <span>
          <span class="text-label">{connection.name}</span>
          <span class="text-mono text-muted-foreground block font-mono">
            {connection.app_name ?? connection.address} · {connection.port}
          </span>
        </span>
        <Button variant="destructive" onclick={() => (removing = connection.name)}>
          {t('common.remove')}
        </Button>
      </li>
    {:else}
      <li><EmptyState message={t('connections.empty')} /></li>
    {/each}
  </ul>
</Card>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('connections.removeConfirm', { name: removing ?? '' })}
  action={t('common.remove')}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
