<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- «Войти с другого устройства» (/cloud/link): opened from the first screen of the messenger, so back leads there. -->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import CloudScreen from '$lib/cloud/CloudScreen.svelte';
  import LinkNewDevice from '$lib/cloud/LinkNewDevice.svelte';
</script>

<CloudScreen title={$t('cloud_link_new_title')} back="/messenger">
  <LinkNewDevice />
</CloudScreen>
