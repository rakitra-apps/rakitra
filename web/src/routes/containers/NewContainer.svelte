<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import TextArea from '#lib/components/ui/TextArea.svelte';
  import {
    InvalidLine,
    envPair,
    lines,
    port,
    volume,
    words,
    type Engine,
    type NewContainer,
  } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  const RESTARTS = ['no', 'on_failure', 'unless_stopped', 'always'] as const;

  let { server, engine, made }: { server: string; engine: Engine; made: () => void } = $props();

  let name = $state('');
  let image = $state('');
  let restart = $state<(typeof RESTARTS)[number]>('unless_stopped');
  let ports = $state('');
  let env = $state('');
  let volumes = $state('');
  let args = $state('');
  let secrets = $state('');
  let configs = $state('');
  let capabilities = $state('');
  let network = $state('');
  let pod = $state('');
  let memory = $state('');
  let privileged = $state(false);
  let hostNetwork = $state(false);
  let error = $state<string | null>(null);
  let busy = $state(false);

  function body(): NewContainer {
    return {
      engine,
      name: name.trim(),
      image: image.trim(),
      restart,
      ports: lines(ports).map(port),
      env: lines(env).map(envPair),
      volumes: lines(volumes).map(volume),
      args: lines(args),
      secrets: words(secrets),
      configs: words(configs),
      capabilities: words(capabilities),
      privileged,
      host_network: hostNetwork,
      ...(network.trim() ? { network: network.trim() } : {}),
      ...(pod.trim() ? { pod: pod.trim() } : {}),
      ...(memory ? { memory_mib: Number(memory) } : {}),
    };
  }

  async function create(event: SubmitEvent) {
    event.preventDefault();
    let asked: NewContainer;
    try {
      asked = body();
    } catch (failure) {
      if (!(failure instanceof InvalidLine)) throw failure;
      error = t('docker.invalidLine', { line: failure.line });
      return;
    }
    busy = true;
    const answer = await settle(
      sudo(() =>
        api.POST('/v1/servers/{id}/containers', {
          params: { path: { id: server } },
          body: asked,
        }),
      ),
    );
    busy = false;
    error = answer.error;
    if (answer.error !== null) return;
    name = env = '';
    made();
  }
</script>

<Card title={t('docker.newContainer')}>
  <Alert message={error} />
  <form class="flex max-w-md flex-col gap-4" onsubmit={create}>
    <Field label={t('common.name')} bind:value={name} autocomplete="off" required />
    <Field label={t('docker.image')} bind:value={image} autocomplete="off" required />
    <Select
      label={t('docker.restart')}
      value={restart}
      options={RESTARTS.map((value) => ({ value, label: t(`docker.restart.${value}`) }))}
      onchange={(value) => (restart = RESTARTS.find((r) => r === value) ?? 'no')}
    />
    <TextArea label={t('docker.ports')} bind:value={ports} />
    <TextArea label={t('docker.env')} bind:value={env} autocomplete="off" />
    <TextArea label={t('docker.volumes')} bind:value={volumes} />
    <TextArea label={t('docker.args')} bind:value={args} />
    <Field label={t('docker.secrets')} bind:value={secrets} autocomplete="off" />
    <Field label={t('docker.configs')} bind:value={configs} autocomplete="off" />
    <Field label={t('docker.network')} bind:value={network} autocomplete="off" />
    {#if engine === 'podman'}
      <Field label={t('docker.pod')} bind:value={pod} autocomplete="off" />
    {/if}
    <Field label={t('docker.memory')} bind:value={memory} type="number" min="1" />
    <Field label={t('docker.capabilities')} bind:value={capabilities} autocomplete="off" />
    <label class="flex items-center gap-2">
      <input type="checkbox" bind:checked={privileged} />
      {t('docker.privileged')}
    </label>
    <label class="flex items-center gap-2">
      <input type="checkbox" bind:checked={hostNetwork} />
      {t('docker.hostNetwork')}
    </label>
    <div>
      <Button type="submit" variant="default" disabled={busy}>{t('docker.create')}</Button>
    </div>
  </form>
</Card>
