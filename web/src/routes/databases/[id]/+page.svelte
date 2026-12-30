<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import BackupTable from '#lib/components/BackupTable.svelte';
  import ScheduleForm from '#lib/components/ScheduleForm.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { databaseStatus, taskStatus } from '#lib/databases.ts';
  import { formatBytes, formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { poll } from '#lib/poll.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  type Backup = components['schemas']['BackupInfo'];

  const id = $derived(page.params.id ?? '');
  const path = $derived({ params: { path: { id } } });

  const database = new Resource(() => api.GET('/v1/databases/{id}', path));
  const backups = new Resource(() => api.GET('/v1/databases/{id}/backups', path));

  let apps = $state<components['schemas']['AppInfo'][]>([]);
  let app = $state('');
  let envName = $state('');
  let restoring = $state<Backup | null>(null);
  let deleting = $state(false);

  const found = $derived(database.data);
  const environment = $derived(found?.environment_id);
  const attachable = $derived(
    apps.filter((one) => !found?.apps.some((attached) => attached.app_id === one.id)),
  );
  const chosen = $derived(app || (attachable[0]?.id ?? ''));

  $effect(() => {
    void id;
    return poll(5000, () => Promise.all([database.load(), backups.load()]));
  });

  $effect(() => {
    const of = environment;
    if (of === undefined) return;
    void settle(api.GET('/v1/environments/{id}/apps', { params: { path: { id: of } } })).then(
      (answer) => (apps = answer.data?.apps ?? []),
    );
  });

  const appName = (appId: string) => apps.find((one) => one.id === appId)?.name ?? appId;

  async function attach(event: SubmitEvent) {
    event.preventDefault();
    const done = await database.change(() =>
      api.POST('/v1/databases/{id}/apps', {
        ...path,
        body: { app_id: chosen, env_name: envName.trim() || null },
      }),
    );
    if (done) app = envName = '';
  }

  function detach(appId: string) {
    void database.change(() =>
      api.DELETE('/v1/databases/{id}/apps/{app_id}', {
        params: { path: { id, app_id: appId } },
      }),
    );
  }

  function restore() {
    const backup = restoring?.id;
    restoring = null;
    if (backup === undefined) return;
    void backups.change(() =>
      api.POST('/v1/databases/{id}/restore', { ...path, body: { backup_id: backup } }),
    );
  }

  async function remove() {
    deleting = false;
    if (await database.change(() => api.DELETE('/v1/databases/{id}', path))) {
      await goto('/databases');
    }
  }
</script>

<Alert message={database.error} />
{#if found}
  {const shown = $derived(databaseStatus(found))}
  <div class="flex flex-wrap items-center justify-between gap-4">
    <h1 class="text-title">{found.name}</h1>
    <Button variant="destructive" onclick={() => (deleting = true)}>{t('common.delete')}</Button>
  </div>
  <p class="text-muted-foreground flex flex-wrap items-center gap-2">
    <StatusBadge status={shown.status} label={t(shown.label)} />
    <span>{found.engine} · {found.runtime}</span>
    <span class="font-mono">127.0.0.1:{found.port}</span>
    <span>{formatBytes(found.memory_bytes)}</span>
  </p>

  <Card title={t('databases.apps')}>
    <ul class="flex flex-col gap-2">
      {#each found.apps as attached (attached.app_id)}
        <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
          <span>
            <a class="text-label underline" href="/apps/{attached.app_id}">
              {appName(attached.app_id)}
            </a>
            <span class="text-muted-foreground block font-mono">{attached.env_name}</span>
          </span>
          <Button onclick={() => detach(attached.app_id)}>{t('databases.detach')}</Button>
        </li>
      {:else}
        <li class="text-muted-foreground">{t('databases.noApps')}</li>
      {/each}
    </ul>
    {#if found.ready && attachable.length > 0}
      <form class="flex flex-wrap items-end gap-2" onsubmit={attach}>
        <Select
          label={t('databases.app')}
          value={chosen}
          options={attachable.map((one) => ({ value: one.id, label: one.name }))}
          onchange={(value) => (app = value)}
        />
        <Field label={t('databases.envName')} bind:value={envName} placeholder="DATABASE_URL" />
        <Button type="submit" disabled={database.busy}>{t('databases.attach')}</Button>
      </form>
    {/if}
  </Card>

  <Card title={t('backups.title')}>
    <Alert message={backups.error} />
    {#if backups.data}
      {const restored = $derived(backups.data.restore)}
      {#if restored}
        {const state = $derived(taskStatus(restored.state))}
        <p class="flex flex-wrap items-center gap-2">
          {t('backups.lastRestore', { time: formatTime(restored.started_at_unix_ms) })}
          <StatusBadge status={state.status} label={t(state.label)} />
          {#if restored.error}<span class="break-words">{restored.error}</span>{/if}
        </p>
      {/if}
      <div>
        <Button
          disabled={backups.busy || !found.ready}
          onclick={() => void backups.change(() => api.POST('/v1/databases/{id}/backups', path))}
        >
          {t('backups.run')}
        </Button>
      </div>
      {#key id}
        <ScheduleForm
          schedule={backups.data.schedule}
          busy={backups.busy}
          onsave={(body) =>
            void backups.change(() =>
              api.PUT('/v1/databases/{id}/backup-schedule', { ...path, body }),
            )}
          onstop={() =>
            void backups.change(() => api.DELETE('/v1/databases/{id}/backup-schedule', path))}
        />
      {/key}
      <BackupTable backups={backups.data.backups} onrestore={(backup) => (restoring = backup)} />
    {/if}
  </Card>

  <ConfirmDialog
    open={restoring !== null}
    title={t('backups.restore')}
    description={t('backups.restoreConfirm', { name: found.name })}
    action={t('backups.restore')}
    name={found.name}
    onconfirm={restore}
    onclose={() => (restoring = null)}
  />
  <ConfirmDialog
    open={deleting}
    title={t('common.delete')}
    description={t('databases.deleteConfirm', { name: found.name })}
    action={t('common.delete')}
    name={found.name}
    onconfirm={remove}
    onclose={() => (deleting = false)}
  />
{/if}
