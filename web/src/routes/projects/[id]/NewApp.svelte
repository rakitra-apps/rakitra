<script lang="ts">
  import { goto } from '$app/navigation';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { appRequest, type AppForm, type AppType } from '#lib/newApp.ts';
  import { places } from '#lib/places.svelte.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  let { environment }: { environment: string } = $props();

  let form = $state<AppForm>({
    name: '',
    server: places.serverId,
    type: 'native',
    engine: 'podman',
    image: '',
    port: '',
    memory: '',
    cpu: '',
  });
  let error = $state<string | null>(null);
  let busy = $state(false);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    const answer = await settle(
      sudo(() =>
        api.POST('/v1/environments/{id}/apps', {
          params: { path: { id: environment } },
          body: appRequest(form),
        }),
      ),
    );
    busy = false;
    error = answer.error;
    if (answer.data) await goto(`/apps/${answer.data.id}`);
  }
</script>

<form class="flex max-w-md flex-col gap-4 border-t pt-4" onsubmit={submit}>
  <Field label={t('common.name')} bind:value={form.name} required />
  <Select
    label={t('apps.server')}
    value={form.server}
    options={[
      { value: '', label: t('apps.mainServer') },
      ...places.servers
        .filter((server) => server.role === 'worker')
        .map((server) => ({ value: server.id, label: server.name })),
    ]}
    onchange={(server) => (form.server = server)}
  />
  <Select
    label={t('apps.type')}
    value={form.type}
    options={[
      { value: 'native', label: t('apps.typeNative') },
      { value: 'image', label: t('apps.typeImage') },
      { value: 'dockerfile', label: t('apps.typeDockerfile') },
      { value: 'compose', label: t('apps.typeCompose') },
    ]}
    onchange={(type) => (form.type = type as AppType)}
  />
  {#if form.type === 'image'}
    <Field label={t('apps.image')} bind:value={form.image} required />
  {/if}
  {#if form.type === 'image' || form.type === 'dockerfile'}
    <Select
      label={t('apps.engine')}
      value={form.engine}
      options={[
        { value: 'podman', label: 'Podman' },
        { value: 'docker', label: 'Docker' },
      ]}
      onchange={(engine) => (form.engine = engine)}
    />
  {/if}
  {#if form.type !== 'native'}
    <Field
      label={t('apps.port')}
      bind:value={form.port}
      type="text"
      inputmode="numeric"
      pattern="[0-9]+"
      required
    />
  {/if}
  <Field label={t('apps.memory')} bind:value={form.memory} />
  <Field label={t('apps.cpu')} bind:value={form.cpu} />
  <Alert message={error} />
  <Button type="submit" variant="default" disabled={busy}>{t('common.create')}</Button>
</form>
