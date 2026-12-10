<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- «Войти с другого устройства» (/cloud/link): opened from the first screen of the messenger, so back leads there. On a device signed in already it is «Подтвердить это устройство»: only the protection key of the account comes. -->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import CloudScreen from '$lib/cloud/CloudScreen.svelte';
  import LinkNewDevice from '$lib/cloud/LinkNewDevice.svelte';
  import { linkScreen } from '$lib/cloud/link.svelte';
</script>

<CloudScreen title={linkScreen.confirming ? $t('cloud_link_confirm_title') : $t('cloud_link_new_title')} back="/messenger">
  <LinkNewDevice />
</CloudScreen>
