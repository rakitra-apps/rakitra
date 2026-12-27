<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    open,
    title,
    onclose,
    children,
  }: { open: boolean; title: string; onclose: () => void; children: Snippet } = $props();

  const id = $props.id();
  let dialog: HTMLDialogElement | undefined = $state();

  // showModal keeps the focus inside and closes on Escape.
  $effect(() => {
    if (open && !dialog?.open) dialog?.showModal();
    else if (!open && dialog?.open) dialog.close();
  });
</script>

<dialog
  bind:this={dialog}
  aria-labelledby={id}
  class="rounded-panel bg-popover text-popover-foreground backdrop:bg-charcoal/60 m-auto w-full max-w-md border p-6"
  onclose={() => open && onclose()}
>
  {#if open}
    <div class="flex flex-col gap-4">
      <h2 {id} class="text-section">{title}</h2>
      {@render children()}
    </div>
  {/if}
</dialog>
