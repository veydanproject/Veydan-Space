<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The chevron at the end of a row that leads further (16, `--text-3`). -->
<script lang="ts">
  import Icon from '$lib/core/Icon.svelte';
</script>

<span class="chev"><Icon name="chevron-right" size={16} /></span>

<style>
  .chev { flex: none; display: inline-flex; color: var(--text-3); }
</style>
