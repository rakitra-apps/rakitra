<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { t } from '#lib/i18n/index.ts';

  const version = api.GET('/v1/version').then((answer) => answer.data?.version);
</script>

<main class="p-6">
  <h1 class="text-title">{t('app.name')}</h1>
  {#await version then found}
    {#if found}<p class="text-muted-foreground">{t('app.version', { version: found })}</p>{/if}
  {/await}
</main>
