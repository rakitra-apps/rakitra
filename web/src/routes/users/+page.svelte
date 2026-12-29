<script lang="ts">
  import { onMount } from 'svelte';
  import NewUser from './NewUser.svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import Dialog from '#lib/components/ui/Dialog.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import { session } from '#lib/session.svelte.ts';

  type User = components['schemas']['UserInfo'];
  type Action = 'remove' | 'password' | 'factor' | 'sessions';

  let users = $state<User[]>([]);
  let error = $state<string | null>(null);
  let chosen = $state<{ action: Action; user: User } | null>(null);
  let password = $state('');

  async function load() {
    const answer = await settle(api.GET('/v1/users'));
    error = answer.error;
    if (answer.data) ({ users } = answer.data);
  }

  function close() {
    chosen = null;
    password = '';
  }

  function send(action: Action, id: string, secret: string) {
    const params = { path: { id } };
    switch (action) {
      case 'remove':
        return api.DELETE('/v1/users/{id}', { params });
      case 'password':
        return api.PUT('/v1/users/{id}/password', { params, body: { password: secret } });
      case 'factor':
        return api.DELETE('/v1/users/{id}/second-factor', { params });
      case 'sessions':
        return api.DELETE('/v1/users/{id}/sessions', { params });
    }
  }

  async function run() {
    if (!chosen) return;
    const { action, user } = chosen;
    const secret = password;
    close();
    ({ error } = await settle(sudo(() => send(action, user.id, secret))));
    if (error === null) await load();
  }

  function setPassword(event: SubmitEvent) {
    event.preventDefault();
    void run();
  }

  onMount(load);
</script>

<h1 class="text-title">{t('users.title')}</h1>
<p class="text-muted-foreground">{t('users.description')}</p>
<Alert message={error} />
<div class="overflow-x-auto">
  <table class="w-full text-left">
    <thead class="bg-muted">
      <tr>
        <th class="p-2">{t('users.username')}</th>
        <th class="p-2">{t('users.role')}</th>
        <th class="p-2"><span class="sr-only">{t('users.actions')}</span></th>
      </tr>
    </thead>
    <tbody>
      {#each users as user (user.id)}
        <tr class="border-b">
          <td class="p-2">{user.username}</td>
          <td class="p-2">{t(`users.${user.role}`)}</td>
          <td class="p-2">
            {#if user.id !== session.current?.user.id}
              <div class="flex flex-wrap justify-end gap-2">
                <Button onclick={() => (chosen = { action: 'password', user })}>
                  {t('users.password')}
                </Button>
                <Button onclick={() => (chosen = { action: 'factor', user })}>
                  {t('users.factor')}
                </Button>
                <Button onclick={() => (chosen = { action: 'sessions', user })}>
                  {t('users.sessions')}
                </Button>
                <Button variant="destructive" onclick={() => (chosen = { action: 'remove', user })}>
                  {t('users.remove')}
                </Button>
              </div>
            {/if}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
<NewUser oncreated={load} />

<Dialog
  open={chosen?.action === 'password'}
  title={t('users.passwordTitle', { name: chosen?.user.username ?? '' })}
  onclose={close}
>
  <form class="flex flex-col gap-4" onsubmit={setPassword}>
    <Field
      label={t('users.newPassword')}
      type="password"
      bind:value={password}
      autocomplete="new-password"
      required
    />
    <div class="flex justify-end gap-2">
      <Button onclick={close}>{t('common.cancel')}</Button>
      <Button type="submit" variant="default">{t('users.password')}</Button>
    </div>
  </form>
</Dialog>

<ConfirmDialog
  open={chosen?.action === 'remove'}
  title={t('users.remove')}
  description={t('users.removeConfirm', { name: chosen?.user.username ?? '' })}
  action={t('users.remove')}
  name={chosen?.user.username ?? ''}
  onconfirm={run}
  onclose={close}
/>
<ConfirmDialog
  open={chosen?.action === 'factor'}
  title={t('users.factor')}
  description={t('users.factorConfirm', { name: chosen?.user.username ?? '' })}
  action={t('users.factor')}
  onconfirm={run}
  onclose={close}
/>
<ConfirmDialog
  open={chosen?.action === 'sessions'}
  title={t('users.sessions')}
  description={t('users.sessionsConfirm', { name: chosen?.user.username ?? '' })}
  action={t('users.sessions')}
  onconfirm={run}
  onclose={close}
/>
