<script lang="ts">
  // Volumes, networks and disk use.
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import type { Engine, Entry } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Inventory } from '#lib/inventory.svelte.ts';

  let {
    server,
    engine,
    kind,
  }: { server: string; engine: Engine; kind: 'volumes' | 'networks' | 'disk_use' } = $props();

  // The page makes this component anew for another server, engine or kind.
  // svelte-ignore state_referenced_locally
  const list = new Inventory(server, engine, kind);
  const path = $derived({ params: { path: { id: server, engine } } });

  let name = $state('');
  let internal = $state(false);
  let asking = $state<{ remove: string } | { prune: true } | null>(null);

  onMount(list.load);

  function title(item: Entry): string {
    if (item.type === 'disk_use') return item.kind;
    return item.name;
  }

  function detail(item: Entry): string {
    if (item.type === 'disk_use') {
      return `${item.size} · ${item.reclaimable} · ${item.active}/${item.total}`;
    }
    return 'driver' in item ? item.driver : '';
  }

  async function create(event: SubmitEvent) {
    event.preventDefault();
    const made = await list.change(() =>
      kind === 'volumes'
        ? api.POST('/v1/servers/{id}/volumes/{engine}/create', {
            ...path,
            body: { name: name.trim() },
          })
        : api.POST('/v1/servers/{id}/networks/{engine}/create', {
            ...path,
            body: { name: name.trim(), internal },
          }),
    );
    if (made) name = '';
  }

  function confirmed() {
    const what = asking;
    asking = null;
    if (what === null) return;
    void list.change(() => {
      if (kind === 'volumes') {
        return 'prune' in what
          ? api.POST('/v1/servers/{id}/volumes/{engine}/prune', path)
          : api.POST('/v1/servers/{id}/volumes/{engine}/remove', {
              ...path,
              body: { name: what.remove },
            });
      }
      return 'prune' in what
        ? api.POST('/v1/servers/{id}/networks/{engine}/prune', path)
        : api.POST('/v1/servers/{id}/networks/{engine}/remove', {
            ...path,
            body: { name: what.remove },
          });
    });
  }
</script>

<Alert message={list.error} />
<ul class="flex flex-col gap-2">
  {#each list.data?.items ?? [] as item (title(item))}
    <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
      <span>
        <span class="text-label break-all">{title(item)}</span>
        <span class="text-muted-foreground block">{detail(item)}</span>
      </span>
      {#if kind !== 'disk_use'}
        <Button variant="destructive" onclick={() => (asking = { remove: title(item) })}>
          {t('common.remove')}
        </Button>
      {/if}
    </li>
  {:else}
    <li><EmptyState message={t('docker.empty')} /></li>
  {/each}
</ul>
{#if list.data?.next}
  <Button onclick={list.more}>{t('docker.more')}</Button>
{/if}

{#if kind !== 'disk_use'}
  <div>
    <Button variant="destructive" onclick={() => (asking = { prune: true })}>
      {t('docker.prune')}
    </Button>
  </div>
  <form class="flex max-w-md flex-col gap-4" onsubmit={create}>
    <Field label={t('common.name')} bind:value={name} autocomplete="off" required />
    {#if kind === 'networks'}
      <label class="flex items-center gap-2">
        <input type="checkbox" bind:checked={internal} />
        {t('docker.internal')}
      </label>
    {/if}
    <div>
      <Button type="submit" variant="default" disabled={list.busy}>{t('docker.create')}</Button>
    </div>
  </form>
{/if}

<ConfirmDialog
  open={asking !== null}
  title={asking && 'prune' in asking ? t('docker.prune') : t('common.remove')}
  description={asking && 'remove' in asking
    ? t('docker.removeConfirm', { name: asking.remove })
    : t('docker.pruneConfirm')}
  action={asking && 'prune' in asking ? t('docker.prune') : t('common.remove')}
  {...asking && 'remove' in asking && kind === 'volumes' ? { name: asking.remove } : {}}
  onconfirm={confirmed}
  onclose={() => (asking = null)}
/>
