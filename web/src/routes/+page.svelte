<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import AppTable from '#lib/components/AppTable.svelte';
  import ServerUsageCard from '#lib/components/ServerUsageCard.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';

  let apps = $state<components['schemas']['AppListing'][]>([]);
  let error = $state<string | null>(null);

  onMount(async () => {
    const answer = await settle(api.GET('/v1/apps'));
    error = answer.error;
    apps = answer.data?.apps ?? [];
  });

  const servers = $derived(
    places.servers.filter((server) => !places.serverId || server.id === places.serverId),
  );
  const shown = $derived(
    apps
      .filter((app) => !places.projectId || app.project_id === places.projectId)
      .map((app) => ({ ...app, place: `${app.project_name} / ${app.environment_name}` })),
  );
</script>

<h1 class="text-title">{t('nav.overview')}</h1>
<Alert message={error ?? places.error} />
<div class="grid gap-4 lg:grid-cols-2">
  {#each servers as server (server.id)}
    <ServerUsageCard {server} />
  {/each}
</div>
<h2 class="text-section">{t('apps.title')}</h2>
<AppTable apps={shown} />
