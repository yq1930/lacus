<script setup lang="ts">
/** Figures in a row of tiles, each label under its value. */
defineProps<{ tiles: { key: string; label: string; value: string; title?: string; detail?: string; tone?: "primary" }[] }>()
</script>

<template>
  <dl class="usage-tiles">
    <div v-for="tile in tiles" :key="tile.key" v-tooltip="tile.title" class="usage-tile" :data-tone="tile.tone">
      <dd v-if="tile.detail" class="usage-tile-detail">{{ tile.detail }}</dd>
      <dt>{{ tile.label }}</dt>
      <dd>{{ tile.value }}</dd>
    </div>
  </dl>
</template>

<style scoped>
.usage-tiles { display: grid; margin: 0; grid-template-columns: repeat(auto-fit, minmax(128px, 1fr)); gap: var(--space-4); }
.usage-tile { display: flex; min-width: 0; flex-direction: column-reverse; gap: var(--space-1); }
.usage-tile dt { color: var(--muted-foreground); font-size: var(--text-sm); }
.usage-tile dd { margin: 0; font-size: var(--text-title); font-weight: var(--weight-semibold); line-height: var(--leading-tight); white-space: nowrap; }
.usage-tile[data-tone="primary"] dd:not(.usage-tile-detail) { color: var(--primary-ink); }
.usage-tile dd.usage-tile-detail { margin: 0; overflow: hidden; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-weight: var(--weight-regular); font-variant-numeric: tabular-nums; line-height: 1.3; text-overflow: ellipsis; white-space: nowrap; }
</style>
