<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import BuildLog from '#lib/components/BuildLog.svelte';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { poll } from '#lib/poll.ts';
  import { sudo } from '#lib/reauth.svelte.ts';
  import Deploy from './Deploy.svelte';

  type Deployment = components['schemas']['DeploymentInfo'];
  type Release = components['schemas']['ReleaseInfo'];

  const context = useApp();
  const id = context.app.id;
  const path = { params: { path: { id } } };

  let deployments = $state<Deployment[]>([]);
  let releases = $state<Release[]>([]);
  let shown = $state<string | null>(null);
  let rollingBack = $state<Release | null>(null);
  let error = $state<string | null>(null);
  let loadError = $state<string | null>(null);

  async function load() {
    const [list, kept] = await Promise.all([
      settle(api.GET('/v1/apps/{id}/deployments', path)),
      settle(api.GET('/v1/apps/{id}/releases', path)),
    ]);
    loadError = list.error ?? kept.error;
    deployments = list.data?.deployments ?? deployments;
    releases = kept.data?.releases ?? releases;
  }

  $effect(() => poll(3000, load));

  function started(deployment: Deployment) {
    shown = deployment.id;
    void load();
  }

  async function rollBack(release: Release) {
    rollingBack = null;
    const answer = await settle(
      sudo(() =>
        api.POST('/v1/apps/{id}/deployments', {
          ...path,
          body: { kind: 'rollback', release_id: release.id },
        }),
      ),
    );
    error = answer.error;
    if (answer.data) started(answer.data);
  }

  function status(state: Deployment['state']) {
    if (state === 'live') return 'online';
    return state === 'failed' ? 'offline' : 'info';
  }
</script>

<Alert message={error ?? loadError} />
<Deploy onstarted={started} />

<Card title={t('deployments.title')}>
  {#if deployments.length === 0}
    <EmptyState message={t('deployments.empty')} />
  {:else}
    <div class="overflow-x-auto">
      <table class="w-full text-left">
        <thead class="bg-muted">
          <tr>
            <th class="p-2">{t('deployments.created')}</th>
            <th class="p-2">{t('deployments.kind')}</th>
            <th class="p-2">{t('deployments.actor')}</th>
            <th class="p-2">{t('deployments.state')}</th>
            <th class="p-2"><span class="sr-only">{t('deployments.log')}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each deployments as deployment (deployment.id)}
            <tr class="border-b">
              <td class="p-2">{formatTime(deployment.created_at_unix_ms)}</td>
              <td class="p-2">{t(`kind.${deployment.kind}`)}</td>
              <td class="p-2">{deployment.actor}</td>
              <td class="p-2">
                <StatusBadge
                  status={status(deployment.state)}
                  label={t(`state.${deployment.state}`)}
                />
                {#if deployment.failure}
                  <span class="block">{t(`failure.${deployment.failure}`)}</span>
                {/if}
              </td>
              <td class="p-2 text-right">
                <Button onclick={() => (shown = deployment.id)}>{t('deployments.showLog')}</Button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</Card>

{#if shown}
  <Card title={t('deployments.log')}>
    {#key shown}
      <BuildLog deployment={shown} onfinished={() => void load()} />
    {/key}
  </Card>
{/if}

{#if releases.length > 0}
  <Card title={t('deployments.releases')}>
    <ul class="flex flex-col gap-2">
      {#each releases as release (release.id)}
        <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
          <span>
            {formatTime(release.created_at_unix_ms)}
            <span class="text-mono text-muted-foreground block font-mono break-all">
              {release.program}
            </span>
          </span>
          {#if release.live}
            <StatusBadge status="online" label={t('deployments.live')} />
          {:else if release.live_at_unix_ms != null}
            <Button onclick={() => (rollingBack = release)}>{t('deployments.rollback')}</Button>
          {/if}
        </li>
      {/each}
    </ul>
  </Card>
{/if}

<ConfirmDialog
  open={rollingBack !== null}
  title={t('deployments.rollback')}
  description={t('deployments.rollbackConfirm', {
    time: rollingBack ? formatTime(rollingBack.created_at_unix_ms) : '',
  })}
  action={t('deployments.rollback')}
  onconfirm={() => rollingBack && rollBack(rollingBack)}
  onclose={() => (rollingBack = null)}
/>
