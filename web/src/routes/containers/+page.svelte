<script lang="ts">
  import { onMount } from 'svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import type { Engine } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import Containers from './Containers.svelte';
  import Images from './Images.svelte';
  import Items from './Items.svelte';
  import Level from './Level.svelte';
  import Pods from './Pods.svelte';
  import Registries from './Registries.svelte';
  import Simple from './Simple.svelte';
  import Stacks from './Stacks.svelte';

  const TABS = [
    'containers',
    'pods',
    'images',
    'volumes',
    'networks',
    'stacks',
    'registries',
    'secrets',
    'configs',
    'disk_use',
  ] as const;

  let chosen = $state('');
  let engine = $state<Engine>('docker');
  let tab = $state<(typeof TABS)[number]>('containers');

  const server = $derived(chosen || places.serverId || (places.servers[0]?.id ?? ''));
  const tabs = $derived(TABS.filter((name) => name !== 'pods' || engine === 'podman'));

  function chooseEngine(value: string) {
    engine = value === 'podman' ? 'podman' : 'docker';
    if (engine === 'docker' && tab === 'pods') tab = 'containers';
  }

  onMount(() => void places.load());
</script>

<h1 class="text-title">{t('docker.title')}</h1>
<Alert message={places.error} />
<div class="flex flex-wrap gap-4">
  <Select
    label={t('docker.server')}
    value={server}
    options={places.servers.map((s) => ({ value: s.id, label: s.name }))}
    onchange={(value) => (chosen = value)}
  />
  <Select
    label={t('docker.engine')}
    value={engine}
    options={[
      { value: 'docker', label: 'Docker' },
      { value: 'podman', label: 'Podman' },
    ]}
    onchange={chooseEngine}
  />
</div>

{#if server}
  {#key server}
    <Level {server} />
  {/key}
  <div class="flex flex-wrap gap-2">
    {#each tabs as name (name)}
      <Button
        variant={tab === name ? 'secondary' : 'ghost'}
        aria-pressed={tab === name}
        onclick={() => (tab = name)}
      >
        {t(`docker.tab.${name}`)}
      </Button>
    {/each}
  </div>
  {#key `${server}/${engine}/${tab}`}
    {#if tab === 'containers'}
      <Containers {server} {engine} />
    {:else if tab === 'pods'}
      <Pods {server} />
    {:else if tab === 'images'}
      <Images {server} {engine} />
    {:else if tab === 'stacks'}
      <Stacks {server} {engine} />
    {:else if tab === 'registries'}
      <Registries {server} />
    {:else if tab === 'secrets' || tab === 'configs'}
      <Items {server} kind={tab} />
    {:else}
      <Simple {server} {engine} kind={tab} />
    {/if}
  {/key}
{/if}
