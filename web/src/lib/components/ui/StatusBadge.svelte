<script lang="ts">
  import { t } from '../../i18n/index.ts';

  // Status is always a label beside its colour (docs/07-web-ui-design.md).
  let { status, label }: { status: 'online' | 'warning' | 'offline' | 'info'; label?: string } =
    $props();

  const colors = {
    online: 'text-status-online',
    warning: 'text-status-warning',
    offline: 'text-status-offline',
    info: 'text-status-info',
  };
</script>

<span class="rounded-badge text-label inline-flex items-center gap-1 border px-2 {colors[status]}">
  <span aria-hidden="true">●</span>
  {label ?? t(`status.${status}`)}
</span>
