<script lang="ts">
  import '../app.css';
  import { onMount } from 'svelte';
  import icon from '../../../design/brand/app-icon/app-icon.svg';
  import ReauthDialog from '#lib/components/shell/ReauthDialog.svelte';
  import Shell from '#lib/components/shell/Shell.svelte';
  import SignIn from '#lib/components/shell/SignIn.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { session } from '#lib/session.svelte.ts';

  let { children } = $props();

  onMount(() => void session.load());
</script>

<svelte:head>
  <title>{t('app.name')}</title>
  <link rel="icon" type="image/svg+xml" href={icon} />
</svelte:head>

<!-- Signing in happens in place, so the address asked for is kept. -->
{#if session.status === 'signed_in'}
  <Shell>{@render children()}</Shell>
  <ReauthDialog />
{:else if session.status === 'signed_out'}
  <SignIn />
{:else if session.status === 'unreachable'}
  <main class="flex flex-col items-start gap-4 p-6">
    <p role="alert">{t('error.unreachable')}</p>
    <Button onclick={() => session.load()}>{t('common.retry')}</Button>
  </main>
{:else}
  <p class="p-6" role="status">{t('common.loading')}</p>
{/if}
