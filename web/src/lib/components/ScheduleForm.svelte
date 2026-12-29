<script lang="ts">
  import { untrack } from 'svelte';
  import type { components } from '../api/schema';
  import { t } from '../i18n/index.ts';
  import Button from './ui/Button.svelte';
  import Field from './ui/Field.svelte';

  type Schedule = components['schemas']['BackupScheduleInfo'];

  // The fields start at the schedule that is there when the form appears, so
  // that reading the page again does not undo what is being typed.
  let {
    schedule,
    busy,
    onsave,
    onstop,
  }: {
    schedule: Schedule | undefined | null;
    busy: boolean;
    onsave: (schedule: Schedule) => void;
    onstop: () => void;
  } = $props();

  let hours = $state(untrack(() => String(schedule?.interval_hours ?? 24)));
  let keep = $state(untrack(() => String(schedule?.keep ?? 7)));

  function save(event: SubmitEvent) {
    event.preventDefault();
    onsave({ interval_hours: Number(hours), keep: Number(keep) });
  }
</script>

<p class="text-muted-foreground">
  {schedule
    ? t('backups.scheduled', { hours: schedule.interval_hours, keep: schedule.keep })
    : t('backups.unscheduled')}
</p>
<form class="flex flex-wrap items-end gap-2" onsubmit={save}>
  <Field label={t('backups.every')} bind:value={hours} type="number" min="1" max="720" required />
  <Field label={t('backups.keep')} bind:value={keep} type="number" min="1" max="365" required />
  <Button type="submit" disabled={busy}>{t('common.save')}</Button>
  {#if schedule}
    <Button disabled={busy} onclick={onstop}>{t('backups.stop')}</Button>
  {/if}
</form>
