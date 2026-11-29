<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { isMobile } from '$lib/core/platform';
  import DesktopCloud from '$lib/cloud/CloudPage.svelte';
  import MobileCloud from '$lib/cloud/MobileCloudPage.svelte';
</script>

{#if isMobile}
  <MobileCloud />
{:else}
  <DesktopCloud />
{/if}
