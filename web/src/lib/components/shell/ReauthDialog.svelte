<script lang="ts">
  import { t } from '../../i18n/index.ts';
  import { reauth } from '../../reauth.svelte.ts';
  import { session, type SecondFactor } from '../../session.svelte.ts';
  import Alert from '../ui/Alert.svelte';
  import Button from '../ui/Button.svelte';
  import Dialog from '../ui/Dialog.svelte';
  import Field from '../ui/Field.svelte';

  let password = $state('');
  let code = $state('');
  let recovery = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  function reset() {
    password = code = recovery = '';
    error = null;
  }

  function cancel() {
    reset();
    reauth.finish(false);
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    let second: SecondFactor | undefined;
    if (code.trim()) second = { totp: code.trim() };
    else if (recovery.trim()) second = { recovery_code: recovery.trim() };
    error = await session.reauth(password, second);
    busy = false;
    if (error === null) {
      reset();
      reauth.finish(true);
    }
  }
</script>

<Dialog open={reauth.open} title={t('reauth.title')} onclose={cancel}>
  <form class="flex flex-col gap-4" onsubmit={submit}>
    <p>{t('reauth.description')}</p>
    <Field
      label={t('signIn.password')}
      bind:value={password}
      type="password"
      autocomplete="current-password"
      required
    />
    <Field
      label={t('reauth.code')}
      bind:value={code}
      inputmode="numeric"
      autocomplete="one-time-code"
    />
    <Field label={t('reauth.recovery')} bind:value={recovery} autocomplete="off" />
    <Alert message={error} />
    <div class="flex justify-end gap-2">
      <Button onclick={cancel}>{t('common.cancel')}</Button>
      <Button type="submit" variant="default" disabled={busy}>{t('common.confirm')}</Button>
    </div>
  </form>
</Dialog>
