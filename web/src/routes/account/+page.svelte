<script lang="ts">
  import Passkeys from './Passkeys.svelte';
  import Password from './Password.svelte';
  import SecondFactors from './SecondFactors.svelte';
  import ApiTokens from './ApiTokens.svelte';
  import ActiveSessions from './ActiveSessions.svelte';
  import { t } from '#lib/i18n/index.ts';
  import { session } from '#lib/session.svelte.ts';
</script>

<h1 class="text-title">{t('account.title')}</h1>
<p class="text-muted-foreground">
  {t('account.signedInAs', { username: session.current?.user.username ?? '' })}
</p>
<Password />
<SecondFactors />
<Passkeys />
<ApiTokens />
<ActiveSessions />
