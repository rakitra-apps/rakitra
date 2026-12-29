<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import CopyText from '#lib/components/ui/CopyText.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  type Server = components['schemas']['ServerInfo'];

  const servers = new Resource(() => api.GET('/v1/servers'));

  let name = $state('');
  // The token of the worker just added: shown until the page is left.
  let invite = $state<components['schemas']['WorkerInvite'] | null>(null);
  let host = $state<string | null>(null);
  let removing = $state<Server | null>(null);

  onMount(async () => {
    void servers.load();
    host = (await api.GET('/v1/panel/domain')).data?.host ?? null;
  });

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const added = await servers.change(
      () => api.POST('/v1/servers', { body: { name: name.trim() } }),
      (made) => (invite = made),
    );
    if (added) name = '';
  }

  function remove() {
    const id = removing?.id;
    removing = null;
    if (id === undefined) return;
    if (invite?.server.id === id) invite = null;
    void servers.change(() => api.DELETE('/v1/servers/{id}', { params: { path: { id } } }));
  }
</script>

<h1 class="text-title">{t('servers.title')}</h1>
<Alert message={servers.error} />
<form class="flex max-w-md flex-col gap-4" onsubmit={add}>
  <Field label={t('common.name')} bind:value={name} autocomplete="off" required />
  <div>
    <Button type="submit" variant="default" disabled={servers.busy}>{t('servers.add')}</Button>
  </div>
</form>

{#if invite}
  <Card title={invite.server.name}>
    <CopyText label={t('servers.token')} text={invite.token} />
    <p>{t('servers.tokenUntil', { time: formatTime(invite.token_expires_at_unix_ms) })}</p>
    <CopyText
      label={t('servers.command')}
      text={`rakitra join https://${host ?? '<panel domain>'} --name ${invite.server.name}`}
    />
    <p class="text-muted-foreground">{t('servers.joinNote')}</p>
  </Card>
{/if}

<ul class="flex flex-col gap-2">
  {#each servers.data?.servers ?? [] as server (server.id)}
    <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
      <span>
        <span class="text-label">{server.name}</span>
        <span class="text-muted-foreground block">{t(`servers.role.${server.role}`)}</span>
      </span>
      {#if server.role === 'worker'}
        <span>
          {#if server.certificate_expires_at_unix_ms}
            <StatusBadge status="online" label={t('servers.joined')} />
            <span class="text-muted-foreground block">
              {t('servers.certificateUntil', {
                time: formatTime(server.certificate_expires_at_unix_ms),
              })}
            </span>
          {:else if server.token_expires_at_unix_ms}
            <StatusBadge status="warning" label={t('servers.pending')} />
            <span class="text-muted-foreground block">
              {t('servers.tokenUntil', { time: formatTime(server.token_expires_at_unix_ms) })}
            </span>
          {:else}
            <StatusBadge status="offline" label={t('servers.notJoined')} />
          {/if}
        </span>
        <Button variant="destructive" onclick={() => (removing = server)}>
          {t('common.remove')}
        </Button>
      {/if}
    </li>
  {:else}
    <li><EmptyState message={t('servers.empty')} /></li>
  {/each}
</ul>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('servers.removeConfirm', { name: removing?.name ?? '' })}
  action={t('common.remove')}
  name={removing?.name ?? ''}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
