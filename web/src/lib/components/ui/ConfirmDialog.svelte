<script lang="ts">
  import { t } from '../../i18n/index.ts';
  import Button from './Button.svelte';
  import Dialog from './Dialog.svelte';
  import Field from './Field.svelte';

  // `name` has the user type it, which a deletion asks for.
  let {
    open,
    title,
    description,
    action,
    name,
    onconfirm,
    onclose,
  }: {
    open: boolean;
    title: string;
    description: string;
    action: string;
    name?: string;
    onconfirm: () => void;
    onclose: () => void;
  } = $props();

  let typed = $state('');
  const ready = $derived(name === undefined || typed === name);

  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!ready) return;
    typed = '';
    onconfirm();
  }

  function close() {
    typed = '';
    onclose();
  }
</script>

<Dialog {open} {title} onclose={close}>
  <form class="flex flex-col gap-4" onsubmit={submit}>
    <p>{description}</p>
    {#if name !== undefined}
      <Field label={t('confirm.type', { name })} bind:value={typed} autocomplete="off" />
    {/if}
    <div class="flex justify-end gap-2">
      <Button onclick={close}>{t('common.cancel')}</Button>
      <Button type="submit" variant="destructive" disabled={!ready}>{action}</Button>
    </div>
  </form>
</Dialog>
