<script lang="ts">
  import type { Snippet } from 'svelte';

  let { title, children }: { title: string; children: Snippet } = $props();

  const id = $props.id();
</script>

<section
  class="rounded-card bg-card text-card-foreground flex flex-col gap-4 border p-4"
  aria-labelledby={id}
>
  <h2 {id} class="text-section">{title}</h2>
  {@render children()}
</section>
