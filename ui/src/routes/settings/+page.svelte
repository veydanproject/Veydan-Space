<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { isMobile } from '$lib/core/platform';
  import DesktopSettings from '$lib/core/desktop/SettingsPage.svelte';
  import MobileSettings from '$lib/core/mobile/SettingsPage.svelte';
</script>

{#if isMobile}
  <MobileSettings />
{:else}
  <DesktopSettings />
{/if}
