<script lang="ts">
  import { t } from '../i18n/index.ts';
  import Button from './ui/Button.svelte';
  import Field from './ui/Field.svelte';

  /** Makes something that has only a name. `create` says whether it did. */
  let { label, create }: { label: string; create: (name: string) => Promise<boolean> } = $props();

  let name = $state('');

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (await create(name.trim())) name = '';
  }
</script>

<form class="flex flex-wrap items-end gap-2" onsubmit={submit}>
  <Field {label} bind:value={name} required />
  <Button type="submit">{t('common.create')}</Button>
</form>
