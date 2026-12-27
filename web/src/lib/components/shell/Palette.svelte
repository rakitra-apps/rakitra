<script lang="ts">
  import { matching, type Command } from '../../commands.ts';
  import { t } from '../../i18n/index.ts';
  import Dialog from '../ui/Dialog.svelte';
  import Field from '../ui/Field.svelte';

  let { open, commands, onclose }: { open: boolean; commands: Command[]; onclose: () => void } =
    $props();

  let query = $state('');
  const found = $derived(matching(commands, query));

  function close() {
    query = '';
    onclose();
  }

  function run(command: Command) {
    close();
    command.run();
  }

  // Enter runs the first match; Tab reaches the others.
  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (found[0]) run(found[0]);
  }
</script>

<Dialog {open} title={t('palette.title')} onclose={close}>
  <form onsubmit={submit}>
    <Field label={t('palette.input')} bind:value={query} autocomplete="off" />
  </form>
  {#if found.length === 0}
    <p class="text-muted-foreground" role="status">{t('palette.empty')}</p>
  {:else}
    <ul class="flex max-h-64 flex-col overflow-y-auto">
      {#each found as command (command.id)}
        <li>
          <button
            type="button"
            class="rounded-control hover:bg-accent w-full px-3 py-2 text-left"
            onclick={() => run(command)}
          >
            {command.label}
          </button>
        </li>
      {/each}
    </ul>
  {/if}
</Dialog>
