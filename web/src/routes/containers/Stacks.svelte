<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import TextArea from '#lib/components/ui/TextArea.svelte';
  import type { Engine } from '#lib/engine.ts';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  let { server, engine }: { server: string; engine: Engine } = $props();

  let name = $state('');
  let compose = $state('');
  let error = $state<string | null>(null);
  let made = $state<string | null>(null);
  let busy = $state(false);

  async function create(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    made = null;
    const answer = await settle(
      sudo(() =>
        api.POST('/v1/servers/{id}/stacks', {
          params: { path: { id: server } },
          body: { engine, name: name.trim(), compose },
        }),
      ),
    );
    busy = false;
    error = answer.error;
    if (!answer.data) return;
    made = t('docker.stackMade', {
      count: answer.data.containers.length,
      network: answer.data.network,
    });
    name = compose = '';
  }
</script>

<Card title={t('docker.newStack')}>
  <Alert message={error} />
  {#if made}
    <p role="status">{made}</p>
  {/if}
  <form class="flex max-w-2xl flex-col gap-4" onsubmit={create}>
    <Field label={t('common.name')} bind:value={name} autocomplete="off" required />
    <TextArea label={t('docker.compose')} bind:value={compose} autocomplete="off" required />
    <div>
      <Button type="submit" variant="default" disabled={busy}>{t('docker.create')}</Button>
    </div>
  </form>
</Card>
