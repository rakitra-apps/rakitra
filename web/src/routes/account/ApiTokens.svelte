<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import CopyText from '#lib/components/ui/CopyText.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { places } from '#lib/places.svelte.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  type Info = components['schemas']['ApiTokenInfo'];
  type Access = components['schemas']['TokenAccess'];

  let tokens = $state<Info[]>([]);
  let name = $state('');
  let chosen = $state('');
  let access = $state<Access>('read');
  let days = $state('90');
  let made = $state<string | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let revoking = $state<Info | null>(null);

  const project = $derived(chosen || (places.projects[0]?.id ?? ''));
  const nameOf = (id: string) => places.projects.find((p) => p.id === id)?.name ?? id;

  async function load() {
    const answer = await settle(api.GET('/v1/account/tokens'));
    error = answer.error;
    if (answer.data) ({ tokens } = answer.data);
  }

  async function add(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    made = null;
    const body = {
      name: name.trim(),
      project_id: project,
      access,
      expires_in_days: Number(days),
    };
    const answer = await settle(sudo(() => api.POST('/v1/account/tokens', { body })));
    busy = false;
    error = answer.error;
    if (!answer.data) return;
    made = answer.data.token;
    name = '';
    await load();
  }

  async function revoke(found: Info) {
    revoking = null;
    made = null;
    ({ error } = await settle(
      sudo(() => api.DELETE('/v1/account/tokens/{id}', { params: { path: { id: found.id } } })),
    ));
    if (error === null) await load();
  }

  onMount(load);
</script>

<Card title={t('tokens.title')}>
  <p class="text-muted-foreground">{t('tokens.description')}</p>
  {#if tokens.length === 0}
    <p>{t('tokens.none')}</p>
  {:else}
    <div class="overflow-x-auto">
      <table class="w-full text-left">
        <thead class="bg-muted">
          <tr>
            <th class="p-2">{t('tokens.name')}</th>
            <th class="p-2">{t('tokens.project')}</th>
            <th class="p-2">{t('tokens.access')}</th>
            <th class="p-2">{t('tokens.expires')}</th>
            <th class="p-2">{t('tokens.used')}</th>
            <th class="p-2"><span class="sr-only">{t('tokens.revoke')}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each tokens as found (found.id)}
            <tr class="border-b">
              <td class="p-2">{found.name}</td>
              <td class="p-2">{nameOf(found.project_id)}</td>
              <td class="p-2">{t(`tokens.${found.access}`)}</td>
              <td class="p-2">{formatTime(found.expires_at_unix_ms)}</td>
              <td class="p-2">
                {found.last_used_at_unix_ms === null
                  ? t('tokens.neverUsed')
                  : formatTime(found.last_used_at_unix_ms)}
              </td>
              <td class="p-2 text-right">
                <Button variant="destructive" onclick={() => (revoking = found)}>
                  {t('tokens.revoke')}
                </Button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
  {#if places.projects.length === 0}
    <p>{t('tokens.noProject')}</p>
  {:else}
    <form class="flex max-w-sm flex-col gap-4" onsubmit={add}>
      <Field label={t('tokens.name')} bind:value={name} autocomplete="off" required />
      <Select
        label={t('tokens.project')}
        value={project}
        options={places.projects.map((p) => ({ value: p.id, label: p.name }))}
        onchange={(value) => (chosen = value)}
      />
      <Select
        label={t('tokens.access')}
        value={access}
        options={[
          { value: 'read', label: t('tokens.read') },
          { value: 'write', label: t('tokens.write') },
        ]}
        onchange={(value) => (access = value as Access)}
      />
      <Field label={t('tokens.days')} type="number" bind:value={days} min="1" max="365" required />
      <div>
        <Button type="submit" disabled={busy}>{t('tokens.add')}</Button>
      </div>
    </form>
  {/if}
  {#if made}
    <p role="status">{t('tokens.shown')}</p>
    <CopyText label={t('tokens.token')} text={made} />
  {/if}
  <Alert message={error} />
</Card>

<ConfirmDialog
  open={revoking !== null}
  title={t('tokens.revoke')}
  description={t('tokens.revokeConfirm', { name: revoking?.name ?? '' })}
  action={t('tokens.revoke')}
  onconfirm={() => revoking && revoke(revoking)}
  onclose={() => (revoking = null)}
/>
