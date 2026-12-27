<script lang="ts">
  import '../app.css';
  import icon from '../../../design/brand/app-icon/app-icon.svg';
  import { t } from '#lib/i18n/index.ts';

  let { children } = $props();
</script>

<svelte:head>
  <title>{t('app.name')}</title>
  <link rel="icon" type="image/svg+xml" href={icon} />
</svelte:head>

{@render children()}
