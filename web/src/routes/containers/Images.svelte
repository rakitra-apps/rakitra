<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import type { Engine } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Inventory } from '#lib/inventory.svelte.ts';

  let { server, engine }: { server: string; engine: Engine } = $props();

  // The page makes this component anew for another server or engine.
  // svelte-ignore state_referenced_locally
  const list = new Inventory(server, engine, 'images');
  const path = $derived({ params: { path: { id: server, engine } } });

  let image = $state('');
  let target = $state('');
  let url = $state('');
  let branch = $state('');
  let tag = $state('');
  let asking = $state<{ remove: string } | { prune: true } | null>(null);
  let done = $state(false);

  onMount(list.load);

  async function run(call: () => Promise<{ error?: unknown }>) {
    done = false;
    done = await list.change(call);
  }

  function pull(event: SubmitEvent) {
    event.preventDefault();
    void run(() =>
      api.POST('/v1/servers/{id}/images/{engine}/pull', {
        ...path,
        body: { image: image.trim() },
      }),
    );
  }

  function push() {
    void run(() =>
      api.POST('/v1/servers/{id}/images/{engine}/push', {
        ...path,
        body: { image: image.trim() },
      }),
    );
  }

  function retag() {
    void run(() =>
      api.POST('/v1/servers/{id}/images/{engine}/tag', {
        ...path,
        body: { source: image.trim(), target: target.trim() },
      }),
    );
  }

  function build(event: SubmitEvent) {
    event.preventDefault();
    const from = branch.trim();
    void run(() =>
      api.POST('/v1/servers/{id}/images/{engine}/build', {
        ...path,
        body: { url: url.trim(), tag: tag.trim(), ...(from ? { branch: from } : {}) },
      }),
    );
  }

  function confirmed() {
    const what = asking;
    asking = null;
    if (what === null) return;
    void run(() =>
      'prune' in what
        ? api.POST('/v1/servers/{id}/images/{engine}/prune', path)
        : api.POST('/v1/servers/{id}/images/{engine}/remove', {
            ...path,
            body: { image: what.remove },
          }),
    );
  }
</script>

<Alert message={list.error} />
{#if done}
  <p role="status">{t('docker.done')}</p>
{/if}
<ul class="flex flex-col gap-2">
  {#each list.data?.items ?? [] as item (item.type === 'image' ? `${item.id} ${item.name}` : '')}
    {#if item.type === 'image'}
      <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
        <span>
          <span class="text-label break-all">{item.name}</span>
          <span class="text-muted-foreground block">{item.size}</span>
        </span>
        <span class="flex gap-2">
          <Button onclick={() => (image = item.name)}>{t('docker.tag')}</Button>
          <Button variant="destructive" onclick={() => (asking = { remove: item.name })}>
            {t('common.remove')}
          </Button>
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
<div>
  <Button variant="destructive" onclick={() => (asking = { prune: true })}>
    {t('docker.prune')}
  </Button>
</div>

<Card title={t('docker.image')}>
  <form class="flex max-w-md flex-col gap-4" onsubmit={pull}>
    <Field label={t('docker.image')} bind:value={image} autocomplete="off" required />
    <div class="flex flex-wrap gap-2">
      <Button type="submit" variant="default" disabled={list.busy}>{t('docker.pull')}</Button>
      <Button onclick={push} disabled={list.busy || !image.trim()}>{t('docker.push')}</Button>
    </div>
    <Field label={t('docker.newTag')} bind:value={target} autocomplete="off" />
    <div>
      <Button onclick={retag} disabled={list.busy || !image.trim() || !target.trim()}>
        {t('docker.tag')}
      </Button>
    </div>
  </form>
</Card>

<Card title={t('docker.build')}>
  <form class="flex max-w-md flex-col gap-4" onsubmit={build}>
    <Field label={t('docker.gitUrl')} bind:value={url} type="url" required />
    <Field label={t('docker.gitBranch')} bind:value={branch} />
    <Field label={t('docker.newTag')} bind:value={tag} required />
    <div><Button type="submit" disabled={list.busy}>{t('docker.build')}</Button></div>
  </form>
</Card>

<ConfirmDialog
  open={asking !== null}
  title={asking && 'prune' in asking ? t('docker.prune') : t('common.remove')}
  description={asking && 'remove' in asking
    ? t('docker.removeConfirm', { name: asking.remove })
    : t('docker.pruneConfirm')}
  action={asking && 'prune' in asking ? t('docker.prune') : t('common.remove')}
  onconfirm={confirmed}
  onclose={() => (asking = null)}
/>
