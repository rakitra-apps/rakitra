<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  type Deployment = components['schemas']['DeploymentInfo'];

  let { onstarted }: { onstarted: (deployment: Deployment) => void } = $props();

  const context = useApp();
  const path = { params: { path: { id: context.app.id } } };
  // An app of a registry image takes no source; every other one does.
  const fromImage = Boolean(context.app.container?.image);

  let git = $state(false);
  let image = $state('');
  let files = $state<FileList | undefined>();
  let busy = $state(false);
  let error = $state<string | null>(null);

  onMount(async () => {
    if (!fromImage) git = Boolean((await settle(api.GET('/v1/apps/{id}/git', path))).data);
  });

  async function start(call: () => Promise<{ data?: Deployment; error?: unknown }>) {
    busy = true;
    const answer = await settle(sudo(call));
    busy = false;
    error = answer.error;
    if (answer.data) onstarted(answer.data);
  }

  function deployGit() {
    void start(() => api.POST('/v1/apps/{id}/deployments', { ...path, body: { kind: 'git' } }));
  }

  function deployImage(event: SubmitEvent) {
    event.preventDefault();
    const named = image.trim();
    void start(() =>
      api.POST('/v1/apps/{id}/deployments', {
        ...path,
        body: { kind: 'image', ...(named ? { image: named } : {}) },
      }),
    );
  }

  function upload(event: SubmitEvent) {
    event.preventDefault();
    const archive = files?.[0];
    if (!archive) return;
    void start(() =>
      api.POST('/v1/apps/{id}/deployments', {
        ...path,
        // The body is the archive itself, not JSON.
        body: archive as never,
        bodySerializer: (body) => body as unknown as Blob,
        headers: { 'Content-Type': 'application/gzip' },
      }),
    );
  }
</script>

<div class="flex flex-col gap-4">
  <Alert message={error} />
  {#if fromImage}
    <form class="flex flex-wrap items-end gap-2" onsubmit={deployImage}>
      <Field label={t('deployments.newImage')} bind:value={image} />
      <Button type="submit" variant="default" disabled={busy}>{t('deployments.fromImage')}</Button>
    </form>
  {:else}
    {#if git}
      <div>
        <Button variant="default" disabled={busy} onclick={deployGit}>
          {t('deployments.fromGit')}
        </Button>
      </div>
    {/if}
    <form class="flex flex-wrap items-end gap-2" onsubmit={upload}>
      <label class="flex flex-col gap-1">
        <span class="text-label">{t('deployments.archive')}</span>
        <input type="file" accept=".tar.gz,.tgz,application/gzip" bind:files required />
      </label>
      <Button type="submit" disabled={busy}>{t('deployments.upload')}</Button>
    </form>
  {/if}
</div>
