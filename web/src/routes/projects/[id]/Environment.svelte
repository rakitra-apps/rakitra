<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import AppTable from '#lib/components/AppTable.svelte';
  import Grants from '#lib/components/Grants.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import NewApp from './NewApp.svelte';

  let {
    environment,
    ondeleted,
  }: {
    environment: components['schemas']['EnvironmentInfo'];
    ondeleted: () => void;
  } = $props();

  let apps = $state<components['schemas']['AppInfo'][]>([]);
  let error = $state<string | null>(null);
  let adding = $state(false);
  let access = $state(false);
  let deleting = $state(false);

  async function load(id: string) {
    const answer = await settle(
      api.GET('/v1/environments/{id}/apps', { params: { path: { id } } }),
    );
    error = answer.error;
    apps = answer.data?.apps ?? [];
  }

  $effect(() => void load(environment.id));

  const shown = $derived(
    apps.filter((app) => !places.serverId || app.server_id === places.serverId),
  );

  async function remove() {
    deleting = false;
    ({ error } = await settle(
      sudo(() => api.DELETE('/v1/environments/{id}', { params: { path: { id: environment.id } } })),
    ));
    if (error === null) ondeleted();
  }
</script>

<Card title={environment.name}>
  <Alert message={error} />
  <AppTable apps={shown} />
  <div class="flex flex-wrap gap-2">
    <Button onclick={() => (adding = !adding)} aria-expanded={adding}>{t('apps.new')}</Button>
    <Button onclick={() => (access = !access)} aria-expanded={access}>{t('access.show')}</Button>
    <Button variant="destructive" onclick={() => (deleting = true)}>
      {t('environments.delete')}
    </Button>
  </div>
  {#if adding}
    <NewApp environment={environment.id} />
  {/if}
</Card>
{#if access}
  <Grants
    scope="environments"
    id={environment.id}
    title={t('access.environment', { name: environment.name })}
  />
{/if}

<ConfirmDialog
  open={deleting}
  title={t('environments.delete')}
  description={t('environments.deleteConfirm', { name: environment.name })}
  action={t('environments.delete')}
  name={environment.name}
  onconfirm={remove}
  onclose={() => (deleting = false)}
/>
