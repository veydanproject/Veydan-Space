<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The notes' "more" sheet, mounted once by the mobile shell; the bottom bar opens it. -->
<script lang="ts">
  import NotesMoreSheet from '$lib/notes/mobile/NotesMoreSheet.svelte';
  import { notesMobileUi } from '$lib/notes/mobile/ui.svelte';
</script>

<NotesMoreSheet open={notesMobileUi.moreOpen} onclose={() => (notesMobileUi.moreOpen = false)} />
