<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api/client.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import Button from '#lib/components/ui/Button.svelte';
  import ConfirmDialog from '#lib/components/ui/ConfirmDialog.svelte';
  import EmptyState from '#lib/components/ui/EmptyState.svelte';
  import Field from '#lib/components/ui/Field.svelte';
  import Select from '#lib/components/ui/Select.svelte';
  import TextArea from '#lib/components/ui/TextArea.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { Resource } from '#lib/resource.svelte.ts';

  const KINDS = [
    'rfc2136',
    'acme-dns',
    'cloudflare',
    'digitalocean',
    'hetzner',
    'vultr',
    'linode',
    'desec',
    'route53',
    'gcloud',
  ];

  const providers = new Resource(() => api.GET('/v1/dns-providers'));

  let name = $state('');
  let kind = $state('cloudflare');
  let config = $state('{}');
  let credentials = $state('');
  let removing = $state<components['schemas']['DnsProviderInfo'] | null>(null);

  onMount(providers.load);

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const added = await providers.change(() =>
      api.POST('/v1/dns-providers', {
        body: { name: name.trim(), kind, config: config.trim() || '{}', credentials },
      }),
    );
    if (added) {
      name = credentials = '';
      config = '{}';
    }
  }

  function remove() {
    const id = removing?.id;
    removing = null;
    if (id === undefined) return;
    void providers.change(() => api.DELETE('/v1/dns-providers/{id}', { params: { path: { id } } }));
  }
</script>

<h1 class="text-title">{t('dns.title')}</h1>
<p class="text-muted-foreground">{t('dns.description')}</p>
<Alert message={providers.error} />
<form class="flex max-w-md flex-col gap-4" onsubmit={add}>
  <Field label={t('common.name')} bind:value={name} required />
  <Select
    label={t('dns.kind')}
    value={kind}
    options={KINDS.map((value) => ({ value, label: value }))}
    onchange={(value) => (kind = value)}
  />
  <TextArea label={t('dns.config')} bind:value={config} />
  <Field
    label={t('dns.credentials')}
    bind:value={credentials}
    type="password"
    autocomplete="off"
    required
  />
  <div>
    <Button type="submit" variant="default" disabled={providers.busy}>{t('common.add')}</Button>
  </div>
</form>
<ul class="flex flex-col gap-2">
  {#each providers.data?.providers ?? [] as provider (provider.id)}
    <li class="flex flex-wrap items-center justify-between gap-2 border-b pb-2">
      <span>
        <span class="text-label">{provider.name}</span>
        <span class="text-muted-foreground block">{provider.kind}</span>
      </span>
      <Button variant="destructive" onclick={() => (removing = provider)}>
        {t('common.remove')}
      </Button>
    </li>
  {:else}
    <li><EmptyState message={t('dns.empty')} /></li>
  {/each}
</ul>

<ConfirmDialog
  open={removing !== null}
  title={t('common.remove')}
  description={t('dns.removeConfirm', { name: removing?.name ?? '' })}
  action={t('common.remove')}
  name={removing?.name ?? ''}
  onconfirm={remove}
  onclose={() => (removing = null)}
/>
