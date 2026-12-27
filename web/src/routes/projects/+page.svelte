<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import NameForm from '#lib/components/NameForm.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  let error = $state<string | null>(null);

  async function create(name: string) {
    ({ error } = await settle(sudo(() => api.POST('/v1/projects', { body: { name } }))));
    if (error === null) await places.load();
    return error === null;
  }

  onMount(() => void places.load());
</script>

<h1 class="text-title">{t('projects.title')}</h1>
<Alert message={error ?? places.error} />
<NameForm label={t('projects.new')} {create} />
{#if places.projects.length === 0}
  <EmptyState message={t('projects.empty')} />
{:else}
  <ul class="flex flex-col gap-2">
    {#each places.projects as project (project.id)}
      <li class="rounded-card bg-card border p-4">
        <a class="text-label underline" href="/projects/{project.id}">{project.name}</a>
      </li>
    {/each}
  </ul>
{/if}
