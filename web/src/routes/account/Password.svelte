<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  let password = $state('');
  let repeated = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let done = $state<string | null>(null);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    done = null;
    error = password === repeated ? null : t('account.passwordMismatch');
    if (error) return;
    busy = true;
    ({ error } = await settle(sudo(() => api.PUT('/v1/account/password', { body: { password } }))));
    busy = false;
    if (error === null) {
      password = repeated = '';
      done = t('account.passwordChanged');
    }
  }
</script>

<Card title={t('account.password')}>
  <form class="flex max-w-sm flex-col gap-4" onsubmit={submit}>
    <Field
      label={t('account.newPassword')}
      bind:value={password}
      type="password"
      autocomplete="new-password"
      required
    />
    <Field
      label={t('account.repeatPassword')}
      bind:value={repeated}
      type="password"
      autocomplete="new-password"
      required
    />
    <Alert message={error} />
    <Alert kind="info" message={done} />
    <Button type="submit" variant="default" disabled={busy}>{t('account.changePassword')}</Button>
  </form>
</Card>
