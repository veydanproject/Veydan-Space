<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- Social Recovery (cloud-recovery.md §11): /cloud/recover; back leads to /messenger. -->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import CloudScreen from '$lib/cloud/CloudScreen.svelte';
  import RecoverTrusted from '$lib/cloud/RecoverTrusted.svelte';
</script>

<CloudScreen title={$t('cloud_recover_title')} back="/messenger">
  <RecoverTrusted />
</CloudScreen>
