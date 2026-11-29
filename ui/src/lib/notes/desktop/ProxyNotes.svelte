<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The notes about a proxy, inside its form (an entity view of scope `proxy`). -->
<script lang="ts">
  import EntityNotes from '$lib/notes/components/EntityNotes.svelte';

  let { id, name = '' }: { id: string; name?: string } = $props();
</script>

<EntityNotes kind="proxy" {id} newTitle={name} />
