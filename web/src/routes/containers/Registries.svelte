<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  let { server }: { server: string } = $props();

  const registries = new Resource(() =>
    api.GET('/v1/servers/{id}/registries', { params: { path: { id: server } } }),
  );

  let host = $state('');
  let username = $state('');
  let password = $state('');
  let removing = $state<string | null>(null);

  onMount(registries.load);

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const added = await registries.change(() =>
      api.PUT('/v1/servers/{id}/registries/{host}', {
        params: { path: { id: server, host: host.trim() } },
        body: { username: username.trim(), password },
      }),
    );
    if (added) host = username = password = '';
  }

  function remove() {
    const of = removing;
    removing = null;
    if (of === null) return;
    void registries.change(() =>
      api.DELETE('/v1/servers/{id}/registries/{host}', {
        params: { path: { id: server, host: of } },
      }),
    );
  }
</script>

<Alert message={registries.error} />
<ul class="flex flex-col gap-2">
  {#each registries.data?.registries ?? [] as name (name)}
    <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
      <span class="text-label">{name}</span>
      <Button variant="destructive" onclick={() => (removing = name)}>{t('common.remove')}</Button>
    </li>
  {:else}
    <li><EmptyState message={t('docker.empty')} /></li>
  {/each}
</ul>
<form class="flex max-w-md flex-col gap-4" onsubmit={add}>
  <Field label={t('docker.host')} bind:value={host} autocomplete="off" required />
  <Field label={t('docker.username')} bind:value={username} autocomplete="off" required />
  <Field
    label={t('docker.password')}
    bind:value={password}
    type="password"
    autocomplete="off"
    required
  />
  <div>
    <Button type="submit" variant="default" disabled={registries.busy}>{t('docker.signIn')}</Button>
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
