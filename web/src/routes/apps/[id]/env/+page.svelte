<script lang="ts">
  import { onMount } from 'svelte';
  import { SvelteMap } from 'svelte/reactivity';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import { useApp } from '#lib/appContext.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import CopyText from '#lib/components/ui/CopyText.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import TextArea from '#lib/components/ui/TextArea.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const id = useApp().app.id;
  const variables = new Resource(() => api.GET('/v1/apps/{id}/env', { params: { path: { id } } }));

  let name = $state('');
  let value = $state('');
  let removing = $state<string | null>(null);
  // Values the user asked to see; kept only while the page is open.
  const shown = new SvelteMap<string, string>();

  onMount(variables.load);

  async function save(event: SubmitEvent) {
    event.preventDefault();
    const saved = await variables.change(() =>
      api.PUT('/v1/apps/{id}/env/{name}', {
        params: { path: { id, name: name.trim() } },
        body: { value },
      }),
    );
    if (saved) {
      shown.delete(name.trim());
      name = value = '';
    }
  }

  async function reveal(of: string) {
    const answer = await settle(
      sudo(() => api.GET('/v1/apps/{id}/env/{name}', { params: { path: { id, name: of } } })),
    );
    variables.error = answer.error;
    if (answer.data) shown.set(of, answer.data.value);
  }

  function remove() {
    const of = removing;
    removing = null;
    if (of === null) return;
    shown.delete(of);
    void variables.change(() =>
      api.DELETE('/v1/apps/{id}/env/{name}', { params: { path: { id, name: of } } }),
    );
  }
</script>

<Card title={t('env.title')}>
  <p class="text-muted-foreground">{t('env.description')}</p>
  <Alert message={variables.error} />
  <form class="flex max-w-md flex-col gap-2" onsubmit={save}>
    <Field label={t('env.name')} bind:value={name} autocomplete="off" required />
    <TextArea label={t('env.value')} bind:value autocomplete="off" />
    <div>
      <Button type="submit" variant="default" disabled={variables.busy}>{t('env.set')}</Button>
    </div>
  </form>
  <ul class="flex flex-col gap-2">
    {#each variables.data?.env_vars ?? [] as variable (variable.name)}
      <li class="flex flex-col gap-2 border-b pb-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div>
            <span class="text-mono font-mono break-all">{variable.name}</span>
            <span class="text-muted-foreground block">
              {t('env.updated')}: {formatTime(variable.updated_at_unix_ms)}
            </span>
          </div>
          <div class="flex gap-2">
            {#if shown.has(variable.name)}
              <Button onclick={() => shown.delete(variable.name)}>{t('common.hide')}</Button>
            {:else}
              <Button onclick={() => reveal(variable.name)}>{t('common.show')}</Button>
            {/if}
            <Button variant="destructive" onclick={() => (removing = variable.name)}>
              {t('common.remove')}
            </Button>
          </div>
        </div>
        {#if shown.has(variable.name)}
          <CopyText label={t('env.value')} text={shown.get(variable.name) ?? ''} />
        {/if}
      </li>
    {:else}
      <li><EmptyState message={t('env.empty')} /></li>
    {/each}
  </ul>
</Card>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('env.removeConfirm', { name: removing ?? '' })}
  action={t('common.remove')}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
