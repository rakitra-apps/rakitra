<script lang="ts">
  let { message }: { message: string } = $props();
</script>

<p class="text-muted-foreground rounded-card border border-dashed p-6 text-center">{message}</p>
