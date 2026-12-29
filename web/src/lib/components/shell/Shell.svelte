<script lang="ts">
  import type { Snippet } from 'svelte';
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import icon from '../../../../../design/brand/app-icon/app-icon.svg';
  import { api } from '../../api/client.ts';
  import { settle } from '../../api/errors.ts';
  import type { Command } from '../../commands.ts';
  import { t } from '../../i18n/index.ts';
  import { places } from '../../places.svelte.ts';
  import { session } from '../../session.svelte.ts';
  import { theme } from '../../theme.svelte.ts';
  import Button from '../ui/Button.svelte';
  import Select from '../ui/Select.svelte';
  import { pages } from './nav.ts';
  import Palette from './Palette.svelte';

  /** Where the source of this program is (AGPL-3.0 section 13). */
  const SOURCE = 'https://github.com/rakitra-apps/rakitra';

  let { children }: { children: Snippet } = $props();

  let collapsed = $state(false);
  let palette = $state(false);
  let version = $state<string | null>(null);

  // Read again each time the palette opens, so new apps are in it.
  let apps = $state<{ id: string; name: string }[]>([]);
  $effect(() => {
    if (!palette) return;
    void settle(api.GET('/v1/apps')).then((answer) => (apps = answer.data?.apps ?? apps));
  });

  onMount(() => {
    void places.load();
    api
      .GET('/v1/version')
      .then((answer) => (version = answer.data?.version ?? null))
      .catch(() => {});
  });

  function isCurrent(path: string, href: string): boolean {
    return href === '/' ? path === '/' : path === href || path.startsWith(`${href}/`);
  }

  function shortcut(event: KeyboardEvent) {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      palette = !palette;
    }
  }

  // The server decides who may do what; this only leaves out what would be refused.
  const shown = $derived(
    pages.filter((entry) => !entry.owner || session.current?.user.role === 'owner'),
  );

  const commands = $derived<Command[]>([
    ...shown.map((entry) => ({
      id: `page:${entry.href}`,
      label: t('palette.goTo', { page: t(entry.label) }),
      run: () => void goto(entry.href),
    })),
    ...apps.map((app) => ({
      id: `app:${app.id}`,
      label: t('palette.openApp', { name: app.name }),
      run: () => void goto(`/apps/${app.id}`),
    })),
    ...places.servers.map((server) => ({
      id: `server:${server.id}`,
      label: t('palette.useServer', { name: server.name }),
      run: () => places.chooseServer(server.id),
    })),
    ...places.projects.map((project) => ({
      id: `project:${project.id}`,
      label: t('palette.useProject', { name: project.name }),
      run: () => places.chooseProject(project.id),
    })),
    ...(['system', 'light', 'dark'] as const).map((choice) => ({
      id: `theme:${choice}`,
      label: t(`theme.${choice}`),
      run: () => theme.set(choice),
    })),
    { id: 'sign-out', label: t('signOut'), run: () => void session.signOut() },
  ]);
</script>

<svelte:window onkeydown={shortcut} />

<a class="bg-card sr-only p-2 focus:not-sr-only focus:absolute" href="#content">{t('nav.skip')}</a>

<div class="flex min-h-screen">
  <aside
    class="bg-sidebar text-sidebar-foreground border-sidebar-border flex shrink-0 flex-col gap-2 border-r p-2 {collapsed
      ? 'w-14'
      : 'w-14 md:w-56'}"
  >
    <a class="flex items-center gap-2 p-1" href="/">
      <img class="size-8" src={icon} alt="" />
      <span class="text-label {collapsed ? 'sr-only' : 'sr-only md:not-sr-only'}">
        {t('app.name')}
      </span>
    </a>
    <nav aria-label={t('nav.label')}>
      <ul class="flex flex-col gap-1">
        {#each shown as entry (entry.href)}
          <li>
            <a
              href={entry.href}
              class="rounded-control hover:bg-sidebar-accent aria-[current=page]:bg-sidebar-accent aria-[current=page]:text-label flex gap-2 px-3 py-2"
              aria-current={isCurrent(page.url.pathname, entry.href) ? 'page' : undefined}
              title={t(entry.label)}
            >
              <span aria-hidden="true">{entry.mark}</span>
              <span class={collapsed ? 'sr-only' : 'sr-only md:not-sr-only'}>{t(entry.label)}</span>
            </a>
          </li>
        {/each}
      </ul>
    </nav>
    <Button
      variant="ghost"
      class="mt-auto hidden md:inline-flex"
      aria-expanded={!collapsed}
      aria-label={collapsed ? t('nav.expand') : t('nav.collapse')}
      onclick={() => (collapsed = !collapsed)}
    >
      <span aria-hidden="true">{collapsed ? '»' : '«'}</span>
    </Button>
  </aside>

  <div class="flex min-w-0 flex-1 flex-col">
    <header class="bg-card flex flex-wrap items-center gap-4 border-b px-4 py-2">
      <Select
        label={t('picker.server')}
        value={places.serverId}
        options={[
          { value: '', label: t('picker.allServers') },
          ...places.servers.map((s) => ({ value: s.id, label: s.name })),
        ]}
        onchange={(id) => places.chooseServer(id)}
      />
      <Select
        label={t('picker.project')}
        value={places.projectId}
        options={[
          { value: '', label: t('picker.allProjects') },
          ...places.projects.map((p) => ({ value: p.id, label: p.name })),
        ]}
        onchange={(id) => places.chooseProject(id)}
      />
      <Button class="ml-auto" aria-keyshortcuts="Control+K Meta+K" onclick={() => (palette = true)}>
        {t('palette.open')}
        <kbd class="text-mono text-muted-foreground font-mono">{t('palette.shortcut')}</kbd>
      </Button>
      <Button variant="ghost" onclick={() => session.signOut()}>{t('signOut')}</Button>
    </header>

    <main id="content" class="flex flex-1 flex-col gap-6 p-4 md:p-6">
      {@render children()}
    </main>

    <footer class="text-muted-foreground flex gap-4 border-t px-4 py-2">
      {#if version}<span>{t('app.version', { version })}</span>{/if}
      <a class="underline" href={SOURCE} rel="noreferrer" target="_blank">{t('app.source')}</a>
    </footer>
  </div>
</div>

<Palette open={palette} {commands} onclose={() => (palette = false)} />
