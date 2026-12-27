<script lang="ts">
  import type { HTMLInputAttributes } from 'svelte/elements';

  let {
    label,
    value = $bindable(''),
    ...rest
  }: HTMLInputAttributes & { label: string; value?: string } = $props();

  const id = $props.id();
</script>

<div class="flex flex-col gap-1">
  <label class="text-label" for={id}>{label}</label>
  <input
    {id}
    class="rounded-control border-input bg-background border px-3 py-2"
    bind:value
    {...rest}
  />
</div>
