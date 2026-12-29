<script lang="ts">
  import type { HTMLTextareaAttributes } from 'svelte/elements';

  let {
    label,
    value = $bindable(''),
    ...rest
  }: HTMLTextareaAttributes & { label: string; value?: string } = $props();

  const id = $props.id();
</script>

<div class="flex flex-col gap-1">
  <label class="text-label" for={id}>{label}</label>
  <textarea
    {id}
    class="rounded-control border-input bg-background text-mono border px-3 py-2 font-mono"
    rows="3"
    spellcheck="false"
    bind:value
    {...rest}></textarea>
</div>
