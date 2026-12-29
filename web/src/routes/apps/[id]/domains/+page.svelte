<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import { useApp } from '#lib/appContext.ts';
  import { certificateStatus } from '#lib/certificate.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const path = { params: { path: { id: useApp().app.id } } };
  const domains = new Resource(() => api.GET('/v1/apps/{id}/domains', path));

  let host = $state('');
  let redirect = $state('');
  let removing = $state<components['schemas']['DomainInfo'] | null>(null);

  onMount(domains.load);

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const to = redirect.trim();
    const added = await domains.change(() =>
      api.POST('/v1/apps/{id}/domains', {
        ...path,
        body: { host: host.trim(), ...(to ? { redirect_to: to } : {}) },
      }),
    );
    if (added) host = redirect = '';
  }

  function renew(id: string) {
    void domains.change(() => api.POST('/v1/domains/{id}/renew', { params: { path: { id } } }));
  }

  function remove() {
    const id = removing?.id;
    removing = null;
    if (id === undefined) return;
    void domains.change(() => api.DELETE('/v1/domains/{id}', { params: { path: { id } } }));
  }
</script>

<Card title={t('domains.title')}>
  <Alert message={domains.error} />
  <form class="flex flex-wrap items-end gap-2" onsubmit={add}>
    <Field label={t('domains.host')} bind:value={host} required />
    <Field label={t('domains.redirect')} bind:value={redirect} />
    <Button type="submit" variant="default" disabled={domains.busy}>{t('common.add')}</Button>
  </form>
  <ul class="flex flex-col gap-2">
    {#each domains.data?.domains ?? [] as domain (domain.id)}
      <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
        <div>
          <span class="text-mono font-mono break-all">{domain.host}</span>
          {#if domain.redirect_to}
            <span class="text-muted-foreground block">
              {t('domains.redirectsTo', { host: domain.redirect_to })}
            </span>
          {/if}
          {#if domain.certificate.not_after_unix_ms != null}
            <span class="text-muted-foreground block">
              {t('domains.expires', { time: formatTime(domain.certificate.not_after_unix_ms) })}
            </span>
          {/if}
          {#if domain.certificate.last_error}
            <span class="text-status-offline block">{domain.certificate.last_error}</span>
          {/if}
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <StatusBadge
            status={certificateStatus(domain.certificate.state)}
            label={t(`certificate.${domain.certificate.state}`)}
          />
          <Button onclick={() => renew(domain.id)}>{t('domains.renew')}</Button>
          <Button variant="destructive" onclick={() => (removing = domain)}>
            {t('common.remove')}
          </Button>
        </div>
      </li>
    {:else}
      <li><EmptyState message={t('domains.empty')} /></li>
    {/each}
  </ul>
</Card>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('domains.removeConfirm', { host: removing?.host ?? '' })}
  action={t('common.remove')}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
