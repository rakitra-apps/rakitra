<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { databaseStatus } from '#lib/databases.ts';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import { poll } from '#lib/poll.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const ENGINES = ['postgres', 'mariadb', 'valkey', 'mongodb'];

  const databases = new Resource(() => api.GET('/v1/databases'));

  let environments = $state<{ value: string; label: string }[]>([]);
  let environment = $state('');
  let name = $state('');
  let engine = $state('postgres');
  let memory = $state('');
  let native = $state('container');

  async function loadEnvironments() {
    await places.load();
    const lists = await Promise.all(
      places.projects.map(async (project) => {
        const answer = await settle(
          api.GET('/v1/projects/{id}/environments', { params: { path: { id: project.id } } }),
        );
        return (answer.data?.environments ?? []).map((found) => ({
          value: found.id,
          label: `${project.name} / ${found.name}`,
        }));
      }),
    );
    environments = lists.flat();
    environment ||= environments[0]?.value ?? '';
  }

  onMount(() => {
    void loadEnvironments();
    return poll(5000, databases.load);
  });

  async function create(event: SubmitEvent) {
    event.preventDefault();
    const made = await databases.change(() =>
      api.POST('/v1/environments/{id}/databases', {
        params: { path: { id: environment } },
        body: {
          name: name.trim(),
          engine,
          native: engine === 'postgres' && native === 'native',
          memory: memory.trim() || null,
        },
      }),
    );
    if (made) name = memory = '';
  }
</script>

<h1 class="text-title">{t('databases.title')}</h1>
<p class="text-muted-foreground">{t('databases.description')}</p>
<Alert message={databases.error} />
{#if environments.length > 0}
  <form class="flex max-w-md flex-col gap-4" onsubmit={create}>
    <Select
      label={t('databases.environment')}
      value={environment}
      options={environments}
      onchange={(value) => (environment = value)}
    />
    <Field label={t('common.name')} bind:value={name} maxlength={26} required />
    <Select
      label={t('databases.engine')}
      value={engine}
      options={ENGINES.map((value) => ({ value, label: value }))}
      onchange={(value) => (engine = value)}
    />
    {#if engine === 'postgres'}
      <Select
        label={t('apps.runtime')}
        value={native}
        options={[
          { value: 'container', label: 'container' },
          { value: 'native', label: 'native' },
        ]}
        onchange={(value) => (native = value)}
      />
    {/if}
    <Field label={t('databases.memory')} bind:value={memory} placeholder="256M" />
    <div>
      <Button type="submit" variant="default" disabled={databases.busy}>
        {t('common.create')}
      </Button>
    </div>
  </form>
{/if}
<ul class="flex flex-col gap-2">
  {#each databases.data?.databases ?? [] as database (database.id)}
    {const shown = $derived(databaseStatus(database))}
    <li class="rounded-card bg-card flex flex-wrap items-center justify-between gap-2 border p-4">
      <span>
        <a class="text-label underline" href="/databases/{database.id}">{database.name}</a>
        <span class="text-muted-foreground block">{database.engine} · {database.runtime}</span>
      </span>
      <StatusBadge status={shown.status} label={t(shown.label)} />
    </li>
  {:else}
    {#if databases.data}<li><EmptyState message={t('databases.empty')} /></li>{/if}
  {/each}
</ul>
