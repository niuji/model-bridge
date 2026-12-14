<template>
  <div class="title-row">
    <slot />
    <nav class="model-tabs" aria-label="模型类型">
      <router-link :to="llmPath">LLM</router-link>
      <router-link :to="systemOnePath">SystemOne</router-link>
    </nav>
  </div>
</template>

<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'

const route = useRoute()
const llmPath = computed(() => String(route.meta.llmPath ?? route.path))
const systemOnePath = computed(() => llmPath.value === '/' ? '/system-one' : `/system-one${llmPath.value}`)
</script>

<style scoped>
.title-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px 18px;
}
.model-tabs {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 3px;
  padding: 3px;
  border: 1px solid var(--mb-border);
  border-radius: 8px;
  background: var(--mb-surface-inset);
}
.model-tabs a {
  padding: 5px 12px;
  border-radius: 5px;
  color: var(--mb-text-1);
  font-size: 13px;
  line-height: 20px;
  text-align: center;
  text-decoration: none;
}
.model-tabs a:hover { background: var(--mb-item-hover); }
.model-tabs a.router-link-exact-active {
  background: var(--mb-surface);
  font-weight: 600;
}
@media (max-width: 600px) {
  .title-row { column-gap: 10px; }
  .model-tabs { grid-template-columns: auto auto; }
  .model-tabs a { padding: 4px 6px; font-size: 12px; }
}
</style>
