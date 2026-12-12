<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Добавить устройство» (/cloud/add-device): opened from the page of the cloud, the list of devices and the mandatory
  screen of the protection (its «Confirm another device»), so «Back» and «Done» lead where the person came from; the
  page of the cloud when it was opened directly (task 17 of the review of 2026-12-12).
-->
<script lang="ts">
  import { afterNavigate } from '$app/navigation';
  import { t } from '$lib/core/i18n';
  import CloudScreen from '$lib/cloud/CloudScreen.svelte';
  import LinkAddDevice from '$lib/cloud/LinkAddDevice.svelte';
  import { cameFrom } from '$lib/cloud/link.svelte';

  const HERE = '/cloud/add-device';
  let back = $state('/cloud');
  afterNavigate(({ from }) => {
    back = cameFrom(from?.url, HERE, '/cloud');
  });
</script>

<CloudScreen title={$t('cloud_link_add_title')} {back}>
  <LinkAddDevice doneHref={back} />
</CloudScreen>
