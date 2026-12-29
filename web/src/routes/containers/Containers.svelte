<script lang="ts">
  import { onMount } from 'svelte';
  import { resolve } from '$app/paths';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import type { Engine } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Inventory } from '#lib/inventory.svelte.ts';
  import NewContainer from './NewContainer.svelte';

  let { server, engine }: { server: string; engine: Engine } = $props();

  // The page makes this component anew for another server or engine.
  // svelte-ignore state_referenced_locally
  const list = new Inventory(server, engine, 'containers');

  onMount(list.load);
</script>

<Alert message={list.error} />
<ul class="flex flex-col gap-2">
  {#each list.data?.items ?? [] as item (item.type === 'container' ? item.id : '')}
    {#if item.type === 'container'}
      <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
        <span>
          <a
            class="text-label underline"
            href={resolve('/containers/[server]/[engine]/[name]', {
              server,
              engine,
              name: item.name,
            })}
          >
            {item.name}
          </a>
          <span class="text-muted-foreground block break-all">{item.image} {item.ports}</span>
        </span>
        <span>
          {#if item.rakitra}
            <span class="text-muted-foreground">{t('docker.managed')}</span>
          {/if}
          <span>{item.status}</span>
        </span>
      </li>
    {/if}
  {:else}
    <li><EmptyState message={t('docker.empty')} /></li>
  {/each}
</ul>
{#if list.data?.next}
  <Button onclick={list.more}>{t('docker.more')}</Button>
{/if}
<NewContainer {server} {engine} made={list.load} />
