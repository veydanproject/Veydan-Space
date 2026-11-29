<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { isMobile } from '$lib/core/platform';
  import DesktopNotes from '$lib/notes/desktop/NotesPage.svelte';
  import MobileNotes from '$lib/notes/mobile/NotesPage.svelte';
</script>

{#if isMobile}
  <MobileNotes />
{:else}
  <DesktopNotes />
{/if}
