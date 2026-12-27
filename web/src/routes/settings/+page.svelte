<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { errorCode } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { certificateStatus } from '#lib/certificate.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const panel = new Resource(() => api.GET('/v1/panel'));
  // No domain yet is a 404, which is no failure of the page.
  const domain = new Resource<components['schemas']['PanelDomain']>(async () => {
    const answer = await api.GET('/v1/panel/domain');
    return errorCode(answer.error) === 'not_found' ? { data: undefined } : answer;
  });

  let host = $state('');
  let switching = $state(false);

  const mode = $derived(panel.data?.mode);
  const next = $derived(mode === 'public' ? 'private' : 'public');
  const switchLabel = $derived(t(next === 'public' ? 'panel.makePublic' : 'panel.makePrivate'));

  onMount(async () => {
    void panel.load();
    await domain.load();
    host = domain.data?.host ?? '';
  });

  async function save(event: SubmitEvent) {
    event.preventDefault();
    await domain.change(() => api.PUT('/v1/panel/domain', { body: { host: host.trim() } }));
    await panel.load();
  }

  function apply() {
    switching = false;
    const to = next;
    void panel.change(() => api.PUT('/v1/panel/mode', { body: { mode: to } }));
  }
</script>

<h1 class="text-title">{t('settings.title')}</h1>
<Card title={t('panel.title')}>
  <Alert message={panel.error} />
  {#if mode}
    <p class="text-label">{t(`panel.${mode}`)}</p>
    <p class="text-muted-foreground">{t(`panel.${mode}Description`)}</p>
    {#if panel.data?.pending}
      <p role="status">
        {t('panel.pending', {
          mode: t(`panel.${panel.data.pending.back_to}`),
          time: formatTime(panel.data.pending.deadline_unix_ms),
        })}
      </p>
      <div>
        <Button
          variant="default"
          disabled={panel.busy}
          onclick={() => panel.change(() => api.POST('/v1/panel/confirm'))}
        >
          {t('panel.confirm')}
        </Button>
      </div>
    {:else}
      <div>
        <Button disabled={panel.busy} onclick={() => (switching = true)}>{switchLabel}</Button>
      </div>
    {/if}
  {/if}
</Card>

<Card title={t('panel.domain')}>
  <Alert message={domain.error} />
  {#if domain.data}
    <StatusBadge
      status={certificateStatus(domain.data.certificate.state)}
      label={t(`certificate.${domain.data.certificate.state}`)}
    />
  {/if}
  <form class="flex max-w-md flex-col gap-4" onsubmit={save}>
    <Field label={t('panel.domain')} bind:value={host} required />
    <div>
      <Button type="submit" disabled={domain.busy || mode === 'public'}>
        {t('panel.domainSave')}
      </Button>
    </div>
  </form>
</Card>

<ConfirmDialog
  open={switching}
  title={switchLabel}
  description={t('panel.switchConfirm')}
  action={switchLabel}
  onconfirm={apply}
  onclose={() => (switching = false)}
/>
