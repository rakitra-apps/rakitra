<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import Card from '#lib/components/ui/Card.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import CopyText from '#lib/components/ui/CopyText.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import { formatTime } from '#lib/format.ts';
  import { t } from '#lib/i18n/index.ts';
  import { createPasskey, passkeysSupported } from '#lib/passkey.ts';
  import { sudo } from '#lib/reauth.svelte.ts';

  type Info = components['schemas']['PasskeyInfo'];

  let passkeys = $state<Info[]>([]);
  let name = $state('');
  let codes = $state<string[]>([]);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let removing = $state<Info | null>(null);

  async function load() {
    const answer = await settle(api.GET('/v1/account/passkeys'));
    error = answer.error;
    if (answer.data) ({ passkeys } = answer.data);
  }

  async function add(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = null;
    codes = [];
    await register();
    busy = false;
  }

  async function register() {
    const started = await settle(sudo(() => api.POST('/v1/account/passkeys/challenge')));
    if (!started.data) {
      error = started.error;
      return;
    }
    const { ceremony, options } = started.data;
    const credential = await createPasskey(options);
    if (!credential) {
      error = t('passkey.stopped');
      return;
    }
    const added = await settle(
      sudo(() =>
        api.POST('/v1/account/passkeys', {
          body: { name: name.trim(), ceremony, credential },
        }),
      ),
    );
    if (!added.data) {
      error = added.error;
      return;
    }
    name = '';
    codes = added.data.recovery_codes;
    await load();
  }

  async function remove(found: Info) {
    removing = null;
    codes = [];
    ({ error } = await settle(
      sudo(() => api.DELETE('/v1/account/passkeys/{id}', { params: { path: { id: found.id } } })),
    ));
    if (error === null) await load();
  }

  onMount(load);
</script>

<Card title={t('account.passkeys')}>
  <p class="text-muted-foreground">{t('account.passkeysDescription')}</p>
  {#if passkeys.length === 0}
    <p>{t('account.passkeysNone')}</p>
  {:else}
    <div class="overflow-x-auto">
      <table class="w-full text-left">
        <thead class="bg-muted">
          <tr>
            <th class="p-2">{t('account.passkeyName')}</th>
            <th class="p-2">{t('account.passkeyDomain')}</th>
            <th class="p-2">{t('account.passkeyAdded')}</th>
            <th class="p-2">{t('account.passkeyUsed')}</th>
            <th class="p-2"><span class="sr-only">{t('account.passkeyRemove')}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each passkeys as found (found.id)}
            <tr class="border-b">
              <td class="p-2">{found.name}</td>
              <td class="text-mono p-2 font-mono">{found.relying_party}</td>
              <td class="p-2">{formatTime(found.created_at_unix_ms)}</td>
              <td class="p-2">
                {found.last_used_at_unix_ms === null
                  ? t('account.passkeyNeverUsed')
                  : formatTime(found.last_used_at_unix_ms)}
              </td>
              <td class="p-2 text-right">
                <Button variant="destructive" onclick={() => (removing = found)}>
                  {t('account.passkeyRemove')}
                </Button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
  {#if passkeysSupported()}
    <form class="flex max-w-sm flex-col gap-4" onsubmit={add}>
      <Field
        label={t('account.passkeyName')}
        bind:value={name}
        autocomplete="off"
        maxlength={63}
        pattern="[a-z0-9]+(-[a-z0-9]+)*"
        title={t('account.passkeyNameHint')}
        required
      />
      <Button type="submit" disabled={busy}>{t('account.passkeyAdd')}</Button>
    </form>
  {:else}
    <p>{t('passkey.unsupported')}</p>
  {/if}
  {#if codes.length > 0}
    <p role="status">{t('account.recoveryShown')}</p>
    <CopyText label={t('account.recovery')} text={codes.join(' ')} />
  {/if}
  <Alert message={error} />
</Card>

<ConfirmDialog
  open={removing !== null}
  title={t('account.passkeyRemoveTitle')}
  description={t('account.passkeyRemoveConfirm', { name: removing?.name ?? '' })}
  action={t('account.passkeyRemove')}
  onconfirm={() => removing && remove(removing)}
  onclose={() => (removing = null)}
/>
