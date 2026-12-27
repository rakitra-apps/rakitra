<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import CopyText from '#lib/components/ui/CopyText.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  let enrollment = $state<string | null>(null);
  let code = $state('');
  let codes = $state<string[]>([]);
  let error = $state<string | null>(null);
  let done = $state<string | null>(null);
  let removing = $state(false);

  const secret = $derived(enrollment ? (new URL(enrollment).searchParams.get('secret') ?? '') : '');

  function clear() {
    error = done = null;
    codes = [];
  }

  async function start() {
    clear();
    const answer = await settle(sudo(() => api.POST('/v1/account/totp')));
    error = answer.error;
    enrollment = answer.data?.otpauth_uri ?? null;
  }

  async function confirm(event: SubmitEvent) {
    event.preventDefault();
    clear();
    const answer = await settle(
      sudo(() => api.PUT('/v1/account/totp', { body: { code: code.trim() } })),
    );
    error = answer.error;
    if (answer.data) {
      enrollment = null;
      code = '';
      codes = answer.data.codes;
    }
  }

  async function remove() {
    removing = false;
    clear();
    ({ error } = await settle(sudo(() => api.DELETE('/v1/account/totp'))));
    if (error === null) done = t('account.totpRemoved');
  }

  async function renew() {
    clear();
    const answer = await settle(sudo(() => api.POST('/v1/account/recovery-codes')));
    error = answer.error;
    codes = answer.data?.codes ?? [];
  }
</script>

<Card title={t('account.totp')}>
  <p class="text-muted-foreground">{t('account.totpDescription')}</p>
  {#if enrollment}
    <p>{t('account.totpKey')}</p>
    <CopyText label={t('account.totpSecret')} text={secret} />
    <CopyText label={t('account.totpUri')} text={enrollment} />
    <form class="flex max-w-sm flex-col gap-4" onsubmit={confirm}>
      <Field
        label={t('account.totpCode')}
        bind:value={code}
        inputmode="numeric"
        autocomplete="one-time-code"
        required
      />
      <Button type="submit">{t('account.totpConfirm')}</Button>
    </form>
  {/if}
  <div class="flex flex-wrap gap-2">
    <Button onclick={start}>{t('account.totpStart')}</Button>
    <Button variant="destructive" onclick={() => (removing = true)}>
      {t('account.totpRemove')}
    </Button>
  </div>
  <h3 class="text-label">{t('account.recovery')}</h3>
  <p class="text-muted-foreground">{t('account.recoveryDescription')}</p>
  <div><Button onclick={renew}>{t('account.recoveryNew')}</Button></div>
  {#if codes.length > 0}
    <p role="status">{t('account.recoveryShown')}</p>
    <CopyText label={t('account.recovery')} text={codes.join(' ')} />
  {/if}
  <Alert message={error} />
  <Alert kind="info" message={done} />
</Card>

<ConfirmDialog
  open={removing}
  title={t('account.totpRemove')}
  description={t('account.totpRemoveConfirm')}
  action={t('account.totpRemove')}
  onconfirm={remove}
  onclose={() => (removing = false)}
/>
