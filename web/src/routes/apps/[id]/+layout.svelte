<script lang="ts">
  import { page } from '$app/state';
  import { api } from '#lib/api/client.ts';
  import { settle } from '#lib/api/errors.ts';
  import type { components } from '#lib/api/schema.d.ts';
  import Alert from '#lib/components/ui/Alert.svelte';
  import { provideApp } from '#lib/appContext.ts';
  import { t } from '#lib/i18n/index.ts';
  import { sections } from './sections.ts';

  let { children } = $props();

  let app = $state<components['schemas']['AppInfo'] | null>(null);
  let error = $state<string | null>(null);

  provideApp({
    get app() {
      return app as components['schemas']['AppInfo'];
    },
    set: (found) => (app = found),
  });

  const id = $derived(page.params.id ?? '');

  $effect(() => {
    const asked = id;
    app = null;
    void settle(api.GET('/v1/apps/{id}', { params: { path: { id: asked } } })).then((answer) => {
      // A slower answer for an app already left is dropped.
      if (asked !== id) return;
      error = answer.error;
      app = answer.data ?? null;
    });
  });
</script>

<Alert message={error} />
{#if app}
  <h1 class="text-title">{app.name}</h1>
  <nav aria-label={t('apps.sections')}>
    <ul class="flex flex-wrap gap-2 border-b pb-2">
      {#each sections as section (section.path)}
        {const href = $derived(`/apps/${app?.id}${section.path}`)}
        <li>
          <a
            {href}
            class="rounded-control hover:bg-accent aria-[current=page]:bg-accent aria-[current=page]:text-label block px-3 py-1"
            aria-current={page.url.pathname === href ? 'page' : undefined}
          >
            {t(section.label)}
          </a>
        </li>
      {/each}
    </ul>
  </nav>
  {#key app.id}
    {@render children()}
  {/key}
{/if}
