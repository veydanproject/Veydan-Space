<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- «Восстановить аккаунт» by the 12 words (/cloud/restore): opened from the first screen of the messenger, so back leads there. -->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import CloudScreen from '$lib/cloud/CloudScreen.svelte';
  import RestoreAccount from '$lib/cloud/RestoreAccount.svelte';
</script>

<CloudScreen title={$t('cloud_restore_title')} back="/messenger">
  <RestoreAccount />
</CloudScreen>
