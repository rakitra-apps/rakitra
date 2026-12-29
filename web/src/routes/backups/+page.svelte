<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import BackupTable from '#lib/components/BackupTable.svelte';
  import ScheduleForm from '#lib/components/ScheduleForm.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { poll } from '#lib/poll.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const storage = new Resource(() => api.GET('/v1/backup-storage'));
  const schedule = new Resource(() => api.GET('/v1/backup-schedule'));
  const backups = new Resource(() => api.GET('/v1/backups'));

  let endpoint = $state('');
  let region = $state('');
  let bucket = $state('');
  let prefix = $state('');
  let accessKey = $state('');
  let secret = $state('');
  let removing = $state(false);

  const set = $derived(storage.data?.storage);

  onMount(() => {
    void storage.load();
    void schedule.load();
    return poll(5000, backups.load);
  });

  async function save(event: SubmitEvent) {
    event.preventDefault();
    const saved = await storage.change(() =>
      api.PUT('/v1/backup-storage', {
        body: {
          endpoint: endpoint.trim(),
          region: region.trim(),
          bucket: bucket.trim(),
          prefix: prefix.trim(),
          access_key_id: accessKey.trim(),
          secret_access_key: secret,
        },
      }),
    );
    if (saved) endpoint = region = bucket = prefix = accessKey = secret = '';
  }

  function remove() {
    removing = false;
    void storage.change(() => api.DELETE('/v1/backup-storage'));
  }
</script>

<h1 class="text-title">{t('backups.title')}</h1>
<p class="text-muted-foreground">{t('backups.description')}</p>

<Card title={t('backups.storage')}>
  <Alert message={storage.error} />
  {#if set}
    <p class="break-all">{set.endpoint} · {set.region} · {set.bucket}/{set.prefix}</p>
    <p class="text-muted-foreground break-all">{t('backups.accessKey')}: {set.access_key_id}</p>
    <div>
      <Button variant="destructive" onclick={() => (removing = true)}>{t('common.remove')}</Button>
    </div>
  {:else if storage.data}
    <p class="text-muted-foreground">{t('backups.noStorage')}</p>
  {/if}
  <form class="flex max-w-md flex-col gap-4" onsubmit={save}>
    <Field label={t('backups.endpoint')} bind:value={endpoint} type="url" required />
    <Field label={t('backups.region')} bind:value={region} required />
    <Field label={t('backups.bucket')} bind:value={bucket} required />
    <Field label={t('backups.prefix')} bind:value={prefix} />
    <Field label={t('backups.accessKey')} bind:value={accessKey} autocomplete="off" required />
    <Field
      label={t('backups.secretKey')}
      bind:value={secret}
      type="password"
      autocomplete="off"
      required
    />
    <div>
      <Button type="submit" variant="default" disabled={storage.busy}>{t('common.save')}</Button>
    </div>
  </form>
</Card>

<Card title={t('backups.own')}>
  <p class="text-muted-foreground">{t('backups.ownDescription')}</p>
  <Alert message={schedule.error} />
  {#if schedule.data}
    <div>
      <Button
        disabled={backups.busy || !set}
        onclick={() => void backups.change(() => api.POST('/v1/backups'))}
      >
        {t('backups.run')}
      </Button>
    </div>
    <ScheduleForm
      schedule={schedule.data.schedule}
      busy={schedule.busy}
      onsave={(body) => void schedule.change(() => api.PUT('/v1/backup-schedule', { body }))}
      onstop={() => void schedule.change(() => api.DELETE('/v1/backup-schedule'))}
    />
  {/if}
</Card>

<Card title={t('backups.all')}>
  <Alert message={backups.error} />
  {#if backups.data}
    <BackupTable backups={backups.data.backups} />
  {/if}
</Card>

<ConfirmDialog
  open={removing}
  title={t('common.remove')}
  description={t('backups.removeConfirm')}
  action={t('common.remove')}
  onconfirm={remove}
  onclose={() => (removing = false)}
/>
