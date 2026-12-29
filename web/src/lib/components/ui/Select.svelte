<script lang="ts">
  let {
    label,
    value,
    options,
    onchange,
  }: {
    label: string;
    value: string;
    options: { value: string; label: string }[];
    onchange: (value: string) => void;
  } = $props();

  const id = $props.id();
</script>

<div class="flex items-center gap-2">
  <label class="text-muted-foreground" for={id}>{label}</label>
  <select
    {id}
    class="rounded-control border-input bg-background border px-2 py-1"
    {value}
    onchange={(event) => onchange(event.currentTarget.value)}
  >
    {#each options as option (option.value)}
      <option value={option.value}>{option.label}</option>
    {/each}
  </select>
</div>
