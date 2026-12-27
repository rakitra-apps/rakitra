<script lang="ts">
  import { page } from '$app/state';
  import { t } from '#lib/i18n/index.ts';
</script>

<main class="p-6">
  <h1 class="text-section">{page.status === 404 ? t('error.notFound') : t('error.unknown')}</h1>
  <p><a class="underline" href="/">{t('error.home')}</a></p>
</main>
