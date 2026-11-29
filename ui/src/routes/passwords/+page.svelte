<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { isMobile } from '$lib/core/platform';
  import DesktopPass from '$lib/pass/desktop/PassPage.svelte';
  import MobilePasswords from '$lib/pass/routes/MobilePasswordsPage.svelte';
</script>

{#if isMobile}
  <MobilePasswords />
{:else}
  <DesktopPass />
{/if}
