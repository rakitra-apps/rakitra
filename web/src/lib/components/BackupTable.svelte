<script lang="ts">
  import type { components } from '../api/schema';
  import { taskStatus } from '../databases.ts';
  import { formatBytes, formatTime } from '../format.ts';
  import { t } from '../i18n/index.ts';
  import Button from './ui/Button.svelte';
  import EmptyState from './ui/EmptyState.svelte';
  import StatusBadge from './ui/StatusBadge.svelte';

  type Backup = components['schemas']['BackupInfo'];

  let { backups, onrestore }: { backups: Backup[]; onrestore?: (backup: Backup) => void } =
    $props();
</script>

{#if backups.length === 0}
  <EmptyState message={t('backups.empty')} />
{:else}
  <div class="overflow-x-auto">
    <table class="w-full text-left">
      <thead class="bg-muted">
        <tr>
          <th class="p-2">{t('backups.started')}</th>
          <th class="p-2">{t('common.name')}</th>
          <th class="p-2">{t('apps.status')}</th>
          <th class="p-2">{t('backups.size')}</th>
          {#if onrestore}<th class="p-2">{t('common.actions')}</th>{/if}
        </tr>
      </thead>
      <tbody>
        {#each backups as backup (backup.id)}
          {const shown = $derived(taskStatus(backup.state))}
          <tr class="border-b">
            <td class="p-2 whitespace-nowrap">{formatTime(backup.created_at_unix_ms)}</td>
            <td class="p-2">{backup.name}</td>
            <td class="p-2">
              <StatusBadge status={shown.status} label={t(shown.label)} />
              {#if backup.error}<span class="block break-words">{backup.error}</span>{/if}
            </td>
            <td class="p-2">{backup.size_bytes != null ? formatBytes(backup.size_bytes) : ''}</td>
            {#if onrestore}
              <td class="p-2">
                {#if backup.state === 'stored'}
                  <Button variant="destructive" onclick={() => onrestore(backup)}>
                    {t('backups.restore')}
                  </Button>
                {/if}
              </td>
            {/if}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
