<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Grants from '#lib/components/Grants.svelte';
  import NameForm from '#lib/components/NameForm.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import Environment from './Environment.svelte';

  type EnvironmentInfo = components['schemas']['EnvironmentInfo'];

  const id = $derived(page.params.id ?? '');

  let project = $state<components['schemas']['ProjectInfo'] | null>(null);
  let environments = $state<EnvironmentInfo[]>([]);
  let error = $state<string | null>(null);
  let deleting = $state(false);

  async function load(of: string) {
    const [found, list] = await Promise.all([
      settle(api.GET('/v1/projects/{id}', { params: { path: { id: of } } })),
      settle(api.GET('/v1/projects/{id}/environments', { params: { path: { id: of } } })),
    ]);
    error = found.error ?? list.error;
    project = found.data ?? null;
    environments = list.data?.environments ?? [];
  }

  $effect(() => void load(id));

  async function createEnvironment(name: string) {
    ({ error } = await settle(
      sudo(() =>
        api.POST('/v1/projects/{id}/environments', {
          params: { path: { id } },
          body: { name },
        }),
      ),
    ));
    if (error !== null) return false;
    await load(id);
    return true;
  }

  async function remove() {
    deleting = false;
    ({ error } = await settle(
      sudo(() => api.DELETE('/v1/projects/{id}', { params: { path: { id } } })),
    ));
    if (error !== null) return;
    await places.load();
    await goto('/projects');
  }
</script>

<Alert message={error} />
{#if project}
  <div class="flex flex-wrap items-center justify-between gap-4">
    <h1 class="text-title">{project.name}</h1>
    <Button variant="destructive" onclick={() => (deleting = true)}>{t('projects.delete')}</Button>
  </div>
  <h2 class="text-section">{t('environments.title')}</h2>
  <NameForm label={t('environments.new')} create={createEnvironment} />
  {#each environments as environment (environment.id)}
    <Environment {environment} ondeleted={() => load(id)} />
  {:else}
    <EmptyState message={t('environments.empty')} />
  {/each}
  <Grants scope="projects" {id} title={t('access.title')} hideForbidden />
  <ConfirmDialog
    open={deleting}
    title={t('projects.delete')}
    description={t('projects.deleteConfirm', { name: project.name })}
    action={t('projects.delete')}
    name={project.name}
    onconfirm={remove}
    onclose={() => (deleting = false)}
  />
{/if}
