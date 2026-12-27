<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import CopyText from '#lib/components/ui/CopyText.svelte';
  import { t } from '#lib/i18n/index.ts';
  import type { Resource } from '#lib/resource.svelte.ts';

  type Source = components['schemas']['GitSourceInfo'];

  let { source, info }: { source: Resource<Source>; info: Source } = $props();

  const id = useApp().app.id;
  const path = { params: { path: { id } } };

  let secret = $state<string | null>(null);
  // The Git host reaches the server by the panel's domain, not by this page's.
  let host = $state<string | null>(null);

  onMount(async () => {
    host = (await settle(api.GET('/v1/panel/domain'))).data?.host ?? null;
  });

  function renew() {
    void source.change(
      () => api.POST('/v1/apps/{id}/git/webhook', path),
      (made) => (secret = made.secret),
    );
  }

  async function remove() {
    if (await source.change(() => api.DELETE('/v1/apps/{id}/git/webhook', path))) secret = null;
  }
</script>

<Card title={t('git.webhook')}>
  <p class="text-muted-foreground">{t('git.webhookDescription')}</p>
  {#if info.has_webhook}
    <p>{t('git.webhookSet')}</p>
  {/if}
  {#if host}
    <CopyText label="GitHub" text={`https://${host}/v1/hooks/${id}/github`} />
    <CopyText label="GitLab" text={`https://${host}/v1/hooks/${id}/gitlab`} />
  {:else}
    <p>{t('git.webhookNoDomain')}</p>
  {/if}
  {#if secret}
    <p role="status">{t('git.webhookSecret')}</p>
    <CopyText label={t('git.webhookSecret')} text={secret} />
  {/if}
  <div class="flex flex-wrap gap-2">
    <Button onclick={renew} disabled={source.busy}>{t('git.webhookNew')}</Button>
    {#if info.has_webhook}
      <Button variant="destructive" onclick={remove}>{t('git.webhookRemove')}</Button>
    {/if}
  </div>
</Card>
