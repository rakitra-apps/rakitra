<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const LEVELS = ['off', 'view', 'manage', 'full'] as const;

  let { server }: { server: string } = $props();

  const path = $derived({ params: { path: { id: server } } });
  const level = new Resource(() => api.GET('/v1/servers/{id}/management', path));

  let lowering = $state<(typeof LEVELS)[number] | null>(null);

  const lower = $derived(
    level.data ? LEVELS.slice(0, LEVELS.indexOf(level.data.level)).toReversed() : [],
  );

  onMount(level.load);

  function apply() {
    const to = lowering;
    lowering = null;
    if (to === null) return;
    void level.change(() =>
      api.PUT('/v1/servers/{id}/management', { ...path, body: { level: to } }),
    );
  }
</script>

<Alert message={level.error} />
{#if level.data}
  <div class="flex flex-wrap items-center gap-2">
    <span>{t('docker.level')}:</span>
    <span class="text-label">{t(`docker.level.${level.data.level}`)}</span>
    {#if level.data.full_until_unix_ms}
      <span class="text-muted-foreground">
        {t('docker.fullUntil', { time: formatTime(level.data.full_until_unix_ms) })}
      </span>
    {/if}
    {#each lower as name (name)}
      <Button variant="ghost" onclick={() => (lowering = name)}>
        {t('docker.lower', { level: t(`docker.level.${name}`) })}
      </Button>
    {/each}
  </div>
  <p class="text-muted-foreground">{t('docker.levelDescription')}</p>
{/if}

<ConfirmDialog
  open={lowering !== null}
  title={t('docker.level')}
  description={t('docker.lowerConfirm')}
  action={lowering ? t('docker.lower', { level: t(`docker.level.${lowering}`) }) : ''}
  onconfirm={apply}
  onclose={() => (lowering = null)}
/>
