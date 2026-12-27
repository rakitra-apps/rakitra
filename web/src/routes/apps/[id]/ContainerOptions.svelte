<script lang="ts">
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import { useApp } from '#lib/appContext.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  const context = useApp();

  let writable = $state(context.app.container?.writable_root ?? false);
  let capabilities = $state((context.app.container?.capabilities ?? []).join(', '));
  let error = $state<string | null>(null);
  let done = $state<string | null>(null);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    done = null;
    const answer = await settle(
      sudo(() =>
        api.PUT('/v1/apps/{id}/container', {
          params: { path: { id: context.app.id } },
          body: {
            writable_root: writable,
            capabilities: capabilities
              .split(',')
              .map((name) => name.trim())
              .filter(Boolean),
          },
        }),
      ),
    );
    error = answer.error;
    if (answer.data) {
      context.set(answer.data);
      done = t('apps.optionsSaved');
    }
  }
</script>

<Card title={t('apps.containerOptions')}>
  <form class="flex max-w-md flex-col gap-4" onsubmit={submit}>
    <label class="flex items-center gap-2">
      <input type="checkbox" bind:checked={writable} />
      <span>{t('apps.writableRoot')}</span>
    </label>
    <Field label={t('apps.capabilities')} bind:value={capabilities} />
    <Alert message={error} />
    <Alert kind="info" message={done} />
    <div><Button type="submit">{t('common.save')}</Button></div>
  </form>
</Card>
