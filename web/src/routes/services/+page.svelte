<script lang="ts">
  import { onMount } from 'svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import Services from './Services.svelte';

  let chosen = $state('');
  const server = $derived(chosen || places.serverId || (places.servers[0]?.id ?? ''));

  onMount(() => void places.load());
</script>

<h1 class="text-title">{t('services.title')}</h1>
<p class="text-muted-foreground">{t('services.description')}</p>
<Alert message={places.error} />
<div>
  <Select
    label={t('docker.server')}
    value={server}
    options={places.servers.map((s) => ({ value: s.id, label: s.name }))}
    onchange={(value) => (chosen = value)}
  />
</div>
{#if server}
  {#key server}
    <Services {server} />
  {/key}
{/if}
