<script lang="ts">
  import { tick } from 'svelte';
  import { t } from '../../i18n/index.ts';
  import Button from './Button.svelte';
  import EmptyState from './EmptyState.svelte';

  let { lines, label }: { lines: string[]; label: string } = $props();

  let follow = $state(true);
  let box: HTMLElement | undefined = $state();

  $effect(() => {
    if (follow && lines.length > 0) {
      void tick().then(() => box && (box.scrollTop = box.scrollHeight));
    }
  });

  // Scrolling up to read stops the following; the button starts it again.
  function scrolled() {
    if (box && box.scrollHeight - box.scrollTop - box.clientHeight > 40) follow = false;
  }
</script>

<div class="flex flex-col gap-2">
  <div>
    <Button aria-pressed={follow} onclick={() => (follow = !follow)}>
      {follow ? t('logs.pause') : t('logs.follow')}
    </Button>
  </div>
  {#if lines.length === 0}
    <EmptyState message={t('logs.empty')} />
  {:else}
    <!-- Focusable, so that it can be scrolled with the keyboard. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div
      bind:this={box}
      onscroll={scrolled}
      role="log"
      aria-label={label}
      tabindex="0"
      class="rounded-control bg-muted text-mono h-96 overflow-auto p-2 font-mono"
    >
      {#each lines as line, index (index)}
        <div class="break-all whitespace-pre-wrap [content-visibility:auto]">{line}</div>
      {/each}
    </div>
  {/if}
</div>
