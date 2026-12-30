<script lang="ts">
  import logoDark from '../../../../../design/brand/horizontal/logo-horizontal-dark.svg';
  import logoLight from '../../../../../design/brand/horizontal/logo-horizontal-light.svg';
  import { t } from '../../i18n/index.ts';
  import { passkeysSupported } from '../../passkey.ts';
  import { session, type SecondFactor } from '../../session.svelte.ts';
  import Alert from '../ui/Alert.svelte';
  import Button from '../ui/Button.svelte';
  import Field from '../ui/Field.svelte';

  let username = $state('');
  let password = $state('');
  let code = $state('');
  let asked = $state(false);
  let recovery = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function passkeyOnly() {
    busy = true;
    error = await session.signInWithPasskey();
    busy = false;
  }

  async function passkeySecond() {
    busy = true;
    error = null;
    const outcome = await session.signInWithPasswordAndPasskey(username, password);
    busy = false;
    if (outcome.kind === 'failed') error = outcome.message;
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = null;
    let second: SecondFactor | undefined;
    if (asked) second = recovery ? { recovery_code: code.trim() } : { totp: code.trim() };
    const outcome = await session.signIn(username, password, second);
    busy = false;
    if (outcome.kind === 'second_factor') asked = true;
    else if (outcome.kind === 'failed') error = outcome.message;
  }
</script>

<main class="mx-auto flex min-h-screen w-full max-w-sm flex-col justify-center gap-6 p-6">
  <img class="h-12 dark:hidden" src={logoLight} alt={t('app.name')} />
  <img class="hidden h-12 dark:block" src={logoDark} alt={t('app.name')} />
  <h1 class="text-section">{t('signIn.title')}</h1>
  <form class="flex flex-col gap-4" onsubmit={submit}>
    <Field label={t('signIn.username')} bind:value={username} autocomplete="username" required />
    <Field
      label={t('signIn.password')}
      bind:value={password}
      type="password"
      autocomplete="current-password"
      required
    />
    {#if asked}
      <p role="status">{t('signIn.secondFactor')}</p>
      <Field
        label={recovery ? t('signIn.recovery') : t('signIn.code')}
        bind:value={code}
        inputmode={recovery ? 'text' : 'numeric'}
        autocomplete="one-time-code"
        required
      />
      <Button
        variant="ghost"
        onclick={() => {
          recovery = !recovery;
          code = '';
        }}
      >
        {recovery ? t('signIn.useCode') : t('signIn.useRecovery')}
      </Button>
      {#if passkeysSupported()}
        <Button onclick={passkeySecond} disabled={busy}>{t('passkey.use')}</Button>
      {/if}
    {/if}
    <Alert message={error} />
    <Button type="submit" variant="default" disabled={busy}>{t('signIn.submit')}</Button>
    {#if !asked && passkeysSupported()}
      <Button onclick={passkeyOnly} disabled={busy}>{t('passkey.signIn')}</Button>
    {/if}
  </form>
</main>
