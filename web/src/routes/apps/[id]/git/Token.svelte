<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import type { Resource } from '#lib/resource.svelte.ts';

  type Source = components['schemas']['GitSourceInfo'];

  let { source, info }: { source: Resource<Source>; info: Source } = $props();

  const path = { params: { path: { id: useApp().app.id } } };

  let username = $state('');
  let token = $state('');

  async function save(event: SubmitEvent) {
    event.preventDefault();
    const user = username.trim();
    const saved = await source.change(() =>
      api.PUT('/v1/apps/{id}/git/token', {
        ...path,
        // The URL the token is meant for: kept only while it stays the same server.
        body: { url: info.url, token, ...(user ? { username: user } : {}) },
      }),
    );
    if (saved) token = username = '';
  }
</script>

<Card title={t('git.token')}>
  {#if info.has_token}
    <p>{t('git.tokenSet')}</p>
  {/if}
  <form class="flex max-w-md flex-col gap-4" onsubmit={save}>
    <Field label={t('git.username')} bind:value={username} autocomplete="off" />
    <Field
      label={t('git.tokenValue')}
      bind:value={token}
      type="password"
      autocomplete="off"
      required
    />
    <div class="flex flex-wrap gap-2">
      <Button type="submit" disabled={source.busy}>{t('git.tokenSave')}</Button>
      {#if info.has_token}
        <Button
          variant="destructive"
          onclick={() => source.change(() => api.DELETE('/v1/apps/{id}/git/token', path))}
        >
          {t('git.tokenRemove')}
        </Button>
      {/if}
    </div>
  </form>
</Card>
