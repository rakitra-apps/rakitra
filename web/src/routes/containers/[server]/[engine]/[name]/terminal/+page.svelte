<script lang="ts">
  import { onMount } from 'svelte';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { FitAddon } from '@xterm/addon-fit';
  import { Terminal } from '@xterm/xterm';
  import '@xterm/xterm/css/xterm.css';
  import Button from '#lib/components/ui/Button.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { reauth } from '#lib/reauth.svelte.ts';
  import { terminalUrl } from '#lib/terminal/socket.ts';
  import { withAdoptedStyles } from '#lib/terminal/styles.ts';

  const { server = '', engine = '', name = '' } = page.params;

  let host: HTMLDivElement;
  let phase = $state<'idle' | 'connecting' | 'open' | 'closed'>('idle');
  let reason = $state('');
  let close: (() => void) | undefined;

  onMount(() => () => close?.());

  async function start() {
    // A WebSocket cannot say that the password is wanted, so it is asked first.
    if (!(await reauth.request())) return;
    close?.();
    phase = 'connecting';

    const terminal = new Terminal({ cursorBlink: true, scrollback: 2000 });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    const unstyle = withAdoptedStyles(document, () => terminal.open(host));
    fit.fit();

    const socket = new WebSocket(terminalUrl(location.origin, { server, engine, name }, terminal));
    socket.binaryType = 'arraybuffer';
    socket.onopen = () => {
      phase = 'open';
      terminal.focus();
    };
    socket.onmessage = (event: MessageEvent<ArrayBuffer | string>) => {
      if (event.data instanceof ArrayBuffer) terminal.write(new Uint8Array(event.data));
    };
    socket.onclose = (event) => {
      phase = 'closed';
      reason = event.reason || t('terminal.refused');
    };

    const encoder = new TextEncoder();
    const send = (data: string | Uint8Array<ArrayBuffer>) => {
      if (socket.readyState === WebSocket.OPEN) socket.send(data);
    };
    terminal.onData((data) => send(encoder.encode(data)));
    terminal.onResize(({ rows, cols }) => send(JSON.stringify({ rows, cols })));
    const resize = new ResizeObserver(() => fit.fit());
    resize.observe(host);

    close = () => {
      socket.onclose = null;
      socket.close();
      resize.disconnect();
      terminal.dispose();
      unstyle();
      close = undefined;
    };
  }
</script>

<h1 class="text-title break-all">{t('terminal.title')}: {name}</h1>
<a
  class="underline"
  href={resolve('/containers/[server]/[engine]/[name]', { server, engine, name })}
>
  {name}
</a>
<div class="flex flex-wrap items-center gap-2">
  <Button variant="default" disabled={phase === 'connecting' || phase === 'open'} onclick={start}>
    {phase === 'closed' ? t('terminal.reopen') : t('terminal.open')}
  </Button>
  <span role="status">
    {#if phase === 'connecting'}
      <StatusBadge status="info" label={t('terminal.connecting')} />
    {:else if phase === 'open'}
      <StatusBadge status="online" label={t('terminal.connected')} />
    {:else if phase === 'closed'}
      <StatusBadge status="offline" label={t('terminal.closed', { reason })} />
    {/if}
  </span>
</div>
<div
  bind:this={host}
  class="h-96 overflow-hidden"
  aria-label={t('terminal.title')}
  role="group"
></div>
