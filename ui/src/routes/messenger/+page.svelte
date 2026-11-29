<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { isMobile } from '$lib/core/platform';
  import DesktopMessenger from '$lib/messenger/pages/MessengerPage.svelte';
  import MobileMessenger from '$lib/messenger/mobile/MobileChats.svelte';
</script>

{#if isMobile}
  <MobileMessenger />
{:else}
  <DesktopMessenger />
{/if}
