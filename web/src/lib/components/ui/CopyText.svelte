<script lang="ts">
  import { t } from '../../i18n/index.ts';
  import Button from './Button.svelte';

  let { text, label }: { text: string; label: string } = $props();

  let copied = $state(false);

  async function copy() {
    // Absent on a page that is not served from a secure origin.
    await navigator.clipboard?.writeText(text);
    copied = navigator.clipboard !== undefined;
  }
</script>

<div class="flex items-start gap-2">
  <code
    class="rounded-control bg-muted text-mono min-w-0 flex-1 p-2 font-mono break-all"
    aria-label={label}
  >
    {text}
  </code>
  <Button onclick={copy}>{copied ? t('common.copied') : t('common.copy')}</Button>
</div>
