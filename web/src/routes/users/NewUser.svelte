<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  type Role = components['schemas']['Role'];

  let { oncreated }: { oncreated: () => void } = $props();

  let username = $state('');
  let password = $state('');
  let role = $state<Role>('member');
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function add(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    ({ error } = await settle(
      sudo(() => api.POST('/v1/users', { body: { username: username.trim(), password, role } })),
    ));
    busy = false;
    if (error !== null) return;
    username = '';
    password = '';
    role = 'member';
    oncreated();
  }
</script>

<Card title={t('users.new')}>
  <form class="flex max-w-sm flex-col gap-4" onsubmit={add}>
    <Field label={t('users.username')} bind:value={username} autocomplete="off" required />
    <Field
      label={t('users.newPassword')}
      type="password"
      bind:value={password}
      autocomplete="new-password"
      required
    />
    <Select
      label={t('users.role')}
      value={role}
      options={[
        { value: 'member', label: t('users.member') },
        { value: 'owner', label: t('users.owner') },
      ]}
      onchange={(value) => (role = value as Role)}
    />
    <div>
      <Button type="submit" disabled={busy}>{t('users.add')}</Button>
    </div>
  </form>
  <Alert message={error} />
</Card>
