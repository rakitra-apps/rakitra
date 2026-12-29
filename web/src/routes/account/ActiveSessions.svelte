<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { session } from '#lib/session.svelte.ts';

  type Info = components['schemas']['SessionInfo'];

  let sessions = $state<Info[]>([]);
  let current = $state('');
  let error = $state<string | null>(null);
  let revoking = $state<Info | null>(null);

  async function load() {
    const answer = await settle(api.GET('/v1/account/sessions'));
    error = answer.error;
    if (answer.data) ({ sessions, current } = answer.data);
  }

  async function revoke(found: Info) {
    revoking = null;
    ({ error } = await settle(
      api.DELETE('/v1/account/sessions/{id}', { params: { path: { id: found.id } } }),
    ));
    if (error !== null) return;
    if (found.id === current) session.clear();
    else await load();
  }

  onMount(load);
</script>

<Card title={t('account.sessions')}>
  <Alert message={error} />
  <div class="overflow-x-auto">
    <table class="w-full text-left">
      <thead class="bg-muted">
        <tr>
          <th class="p-2">{t('account.sessionSource')}</th>
          <th class="p-2">{t('account.sessionAgent')}</th>
          <th class="p-2">{t('account.sessionLastSeen')}</th>
          <th class="p-2">{t('account.sessionExpires')}</th>
          <th class="p-2"><span class="sr-only">{t('account.sessionRevoke')}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each sessions as found (found.id)}
          <tr class="border-b">
            <td class="text-mono p-2 font-mono">{found.source}</td>
            <td class="p-2">{found.user_agent ?? ''}</td>
            <td class="p-2">{formatTime(found.last_seen_at_unix_ms)}</td>
            <td class="p-2">{formatTime(found.expires_at_unix_ms)}</td>
            <td class="flex items-center justify-end gap-2 p-2">
              {#if found.id === current}
                <StatusBadge status="info" label={t('account.sessionCurrent')} />
              {/if}
              <Button variant="destructive" onclick={() => (revoking = found)}>
                {t('account.sessionRevoke')}
              </Button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</Card>

<ConfirmDialog
  open={revoking !== null}
  title={t('account.sessionRevoke')}
  description={t('account.sessionRevokeConfirm', { source: revoking?.source ?? '' })}
  action={t('account.sessionRevoke')}
  onconfirm={() => revoking && revoke(revoking)}
  onclose={() => (revoking = null)}
/>
