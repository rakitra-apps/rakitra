<script lang="ts">
  let { message, kind = 'error' }: { message: string | null; kind?: 'error' | 'info' } = $props();
</script>

{#if message}
  <p
    role={kind === 'error' ? 'alert' : 'status'}
    class="rounded-control border px-3 py-2 {kind === 'error'
      ? 'text-status-offline'
      : 'text-status-info'}"
  >
    {message}
  </p>
{/if}
