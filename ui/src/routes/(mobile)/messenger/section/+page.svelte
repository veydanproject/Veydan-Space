<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { page } from '$app/state';
  import Page from '$lib/messenger/mobile/MobileChats.svelte';
</script>

{#key page.url.searchParams.get('id')}
  <Page kind={page.url.searchParams.get('id') ?? 'dm'} />
{/key}
