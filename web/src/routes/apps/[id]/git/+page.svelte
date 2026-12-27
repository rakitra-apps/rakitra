<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { errorCode } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';
  import Token from './Token.svelte';
  import Webhook from './Webhook.svelte';

  const path = { params: { path: { id: useApp().app.id } } };
  // An app without a source answers 404, which is no failure of the page.
  const source = new Resource<components['schemas']['GitSourceInfo']>(async () => {
    const answer = await api.GET('/v1/apps/{id}/git', path);
    return errorCode(answer.error) === 'not_found' ? { data: undefined } : answer;
  });

  let url = $state('');
  let branch = $state('main');
  let removing = $state(false);

  async function load() {
    await source.load();
    url = source.data?.url ?? '';
    branch = source.data?.branch ?? 'main';
  }

  onMount(load);

  function save(event: SubmitEvent) {
    event.preventDefault();
    void source.change(() =>
      api.PUT('/v1/apps/{id}/git', {
        ...path,
        body: { url: url.trim(), branch: branch.trim() },
      }),
    );
  }

  async function remove() {
    removing = false;
    if (await source.change(() => api.DELETE('/v1/apps/{id}/git', path))) await load();
  }
</script>

<Card title={t('git.title')}>
  <Alert message={source.error} />
  <form class="flex max-w-md flex-col gap-4" onsubmit={save}>
    <Field label={t('git.url')} bind:value={url} type="url" required />
    <Field label={t('git.branch')} bind:value={branch} required />
    <div class="flex flex-wrap gap-2">
      <Button type="submit" variant="default" disabled={source.busy}>{t('git.connect')}</Button>
      {#if source.data}
        <Button variant="destructive" onclick={() => (removing = true)}>{t('git.remove')}</Button>
      {/if}
    </div>
  </form>
</Card>

{#if source.data}
  <Token {source} info={source.data} />
  <Webhook {source} info={source.data} />
{/if}

<ConfirmDialog
  open={removing}
  title={t('git.remove')}
  description={t('git.removeConfirm')}
  action={t('git.remove')}
  onconfirm={remove}
  onclose={() => (removing = false)}
/>
