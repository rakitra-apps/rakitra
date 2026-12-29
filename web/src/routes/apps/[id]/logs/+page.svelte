<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import { useApp } from '#lib/appContext.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import LogViewer from '#lib/components/ui/LogViewer.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { keepLast, logLine } from '#lib/logs.ts';

  const context = useApp();
  const id = context.app.id;

  let lines = $state<string[]>([]);
  let error = $state<string | null>(null);
  let connected = $state<boolean | null>(null);

  onMount(() => {
    let stream: EventSource | undefined;
    let left = false;
    // The last lines first, then those written after them.
    void settle(
      api.GET('/v1/apps/{id}/logs', { params: { path: { id }, query: { lines: 200 } } }),
    ).then((answer) => {
      if (left) return;
      error = answer.error;
      if (!answer.data) return;
      lines = answer.data.entries.map(logLine);
      const cursor = answer.data.cursor;
      const query = cursor ? `?after=${encodeURIComponent(cursor)}` : '';
      stream = new EventSource(`/v1/apps/${id}/logs/stream${query}`);
      stream.onopen = () => (connected = true);
      // The browser reconnects by itself, from the last id it was given.
      stream.onerror = () => (connected = false);
      stream.addEventListener('log', (event) => {
        lines = keepLast([...lines, logLine(JSON.parse(event.data))]);
      });
    });
    return () => {
      left = true;
      stream?.close();
    };
  });
</script>

<Alert message={error} />
{#if connected !== null}
  <p role="status">
    <StatusBadge
      status={connected ? 'online' : 'warning'}
      label={connected ? t('logs.connected') : t('logs.disconnected')}
    />
  </p>
{/if}
<LogViewer {lines} label={t('logs.title')} />
