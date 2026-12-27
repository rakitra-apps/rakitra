<script lang="ts">
  import { api } from '../api/client.ts';
  import { settle } from '../api/errors.ts';
  import { t } from '../i18n/index.ts';
  import { appendChunk } from '../logs.ts';
  import Alert from './ui/Alert.svelte';
  import LogViewer from './ui/LogViewer.svelte';

  let { deployment, onfinished }: { deployment: string; onfinished: () => void } = $props();

  let lines = $state<string[]>([]);
  let error = $state<string | null>(null);

  // Asked for once a second until the deployment has ended and all is read.
  $effect(() => {
    const id = deployment;
    let offset = 0;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    let wasRunning = false;
    lines = [];
    async function read() {
      const answer = await settle(
        api.GET('/v1/deployments/{id}/build-log', {
          params: { path: { id }, query: { offset } },
        }),
      );
      if (stopped) return;
      error = answer.error;
      const chunk = answer.data;
      if (chunk) {
        lines = appendChunk(lines, chunk.text);
        offset = chunk.next;
        if (chunk.finished && !chunk.text) {
          if (wasRunning) onfinished();
          return;
        }
        wasRunning ||= !chunk.finished;
      }
      // A chunk with text may have more behind it.
      timer = setTimeout(read, chunk?.text ? 100 : 1000);
    }
    void read();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  });
</script>

<Alert message={error} />
<LogViewer {lines} label={t('deployments.log')} />
