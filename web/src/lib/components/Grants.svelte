<script lang="ts">
  import { api } from '../api/client.ts';
  import { errorCode, settle } from '../api/errors.ts';
  import type { components } from '../api/schema.d.ts';
  import { t } from '../i18n/index.ts';
  import { sudo } from '../reauth.svelte.ts';
  import Alert from './ui/Alert.svelte';
  import Button from './ui/Button.svelte';
  import Card from './ui/Card.svelte';
  import ConfirmDialog from './ui/ConfirmDialog.svelte';
  import Field from './ui/Field.svelte';
  import Select from './ui/Select.svelte';

  type Role = components['schemas']['GrantRole'];
  type Grant = components['schemas']['GrantInfo'];

  // `hideForbidden` shows nothing to a user who may not manage the access.
  let {
    scope,
    id,
    title,
    hideForbidden = false,
  }: {
    scope: 'projects' | 'environments';
    id: string;
    title: string;
    hideForbidden?: boolean;
  } = $props();

  let grants = $state<Grant[]>([]);
  let username = $state('');
  let role = $state<Role>('viewer');
  let error = $state<string | null>(null);
  let hidden = $state(false);
  let removing = $state<Grant | null>(null);

  async function load(of: string) {
    hidden = hideForbidden;
    const params = { path: { id: of } };
    const answer = await settle(
      (async () => {
        const found =
          scope === 'projects'
            ? await api.GET('/v1/projects/{id}/grants', { params })
            : await api.GET('/v1/environments/{id}/grants', { params });
        hidden = hideForbidden && errorCode(found.error) === 'forbidden';
        return found;
      })(),
    );
    error = answer.error;
    grants = answer.data?.grants ?? [];
  }

  $effect(() => void load(id));

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const options = { params: { path: { id } }, body: { username: username.trim(), role } };
    ({ error } = await settle(
      sudo(() =>
        scope === 'projects'
          ? api.PUT('/v1/projects/{id}/grants', options)
          : api.PUT('/v1/environments/{id}/grants', options),
      ),
    ));
    if (error !== null) return;
    username = '';
    await load(id);
  }

  async function remove(grant: Grant) {
    removing = null;
    const options = { params: { path: { id, username: grant.username } } };
    ({ error } = await settle(
      sudo(() =>
        scope === 'projects'
          ? api.DELETE('/v1/projects/{id}/grants/{username}', options)
          : api.DELETE('/v1/environments/{id}/grants/{username}', options),
      ),
    ));
    if (error === null) await load(id);
  }
</script>

{#if !hidden}
  <Card {title}>
    <p class="text-muted-foreground">{t('access.description')}</p>
    {#if grants.length === 0}
      <p>{t('access.none')}</p>
    {:else}
      <div class="overflow-x-auto">
        <table class="w-full text-left">
          <thead class="bg-muted">
            <tr>
              <th class="p-2">{t('users.username')}</th>
              <th class="p-2">{t('users.role')}</th>
              <th class="p-2"><span class="sr-only">{t('access.remove')}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each grants as grant (grant.username)}
              <tr class="border-b">
                <td class="p-2">{grant.username}</td>
                <td class="p-2">{t(`access.${grant.role}`)}</td>
                <td class="p-2 text-right">
                  <Button variant="destructive" onclick={() => (removing = grant)}>
                    {t('access.remove')}
                  </Button>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    <form class="flex max-w-sm flex-col gap-4" onsubmit={add}>
      <Field label={t('users.username')} bind:value={username} autocomplete="off" required />
      <Select
        label={t('users.role')}
        value={role}
        options={[
          { value: 'viewer', label: t('access.viewer') },
          { value: 'developer', label: t('access.developer') },
          { value: 'admin', label: t('access.admin') },
        ]}
        onchange={(value) => (role = value as Role)}
      />
      <div>
        <Button type="submit">{t('access.give')}</Button>
      </div>
    </form>
    <Alert message={error} />
  </Card>
{/if}

<ConfirmDialog
  open={removing !== null}
  title={t('access.remove')}
  description={t('access.removeConfirm', { name: removing?.username ?? '' })}
  action={t('access.remove')}
  onconfirm={() => removing && remove(removing)}
  onclose={() => (removing = null)}
/>
