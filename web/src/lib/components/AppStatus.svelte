<script lang="ts">
  import { t } from '../i18n/index.ts';
  import type { AppUsage } from '../usage.svelte.ts';
  import StatusBadge from './ui/StatusBadge.svelte';

  let { usage }: { usage: AppUsage | undefined } = $props();
</script>

{#if !usage}
  <StatusBadge status="info" label={t('common.loading')} />
{:else if !usage.measured}
  <StatusBadge status="info" label={t('apps.notMeasured')} />
{:else if usage.instances > 0}
  <StatusBadge status="online" />
{:else}
  <StatusBadge status="offline" label={t('apps.stopped')} />
{/if}
