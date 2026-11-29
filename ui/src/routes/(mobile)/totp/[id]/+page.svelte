<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { page } from '$app/state';
  import Page from '$lib/pass/routes/MobileTotpEntryPage.svelte';
</script>

<!-- Beside the list another row replaces this one in place: a page of its own, loaded anew. -->
{#key page.params.id}
  <Page />
{/key}
