<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { HTMLButtonAttributes } from 'svelte/elements';

  const variants = {
    default: 'bg-primary text-primary-foreground hover:bg-primary/90',
    secondary: 'bg-secondary text-secondary-foreground hover:bg-secondary/80',
    outline: 'border bg-background hover:bg-accent hover:text-accent-foreground',
    ghost: 'hover:bg-accent hover:text-accent-foreground',
    destructive: 'bg-destructive text-destructive-foreground hover:bg-destructive/90',
  };

  let {
    variant = 'outline',
    type = 'button',
    class: extra = '',
    children,
    ...rest
  }: HTMLButtonAttributes & { variant?: keyof typeof variants; children: Snippet } = $props();
</script>

<button
  {type}
  class="rounded-control text-label inline-flex items-center justify-center gap-2 px-3 py-2 disabled:pointer-events-none disabled:opacity-50 {variants[
    variant
  ]} {extra}"
  {...rest}
>
  {@render children()}
</button>
