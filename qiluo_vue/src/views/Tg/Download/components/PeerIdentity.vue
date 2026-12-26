<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { ElAvatar } from 'element-plus'
import { peerDetails, peerIdentity, type Peer } from './peerIdentity'

const props = defineProps<{ peer: Peer; overview?: boolean }>()
const root = ref<HTMLElement>()
const visible = ref(false)
const details = ref<Awaited<ReturnType<typeof peerDetails>>>()
const info = computed(() => peerIdentity(props.peer, details.value))
let observer: IntersectionObserver | undefined

// Element Plus renders off-screen options as well. Only fetch visible profiles.
onMounted(() => {
  if ('peer_id' in props.peer || ('chat_id' in props.peer && props.peer.avatar_data_url)) return
  if (typeof IntersectionObserver === 'undefined') {
    visible.value = true
    return
  }
  observer = new IntersectionObserver(([entry]) => {
    if (entry.isIntersecting) {
      visible.value = true
      observer?.disconnect()
    }
  })
  observer.observe(root.value!)
})
onBeforeUnmount(() => observer?.disconnect())
watch([visible, () => props.peer], async ([show, peer], _, onCleanup) => {
  details.value = undefined
  if (!show || 'peer_id' in peer) return
  let active = true
  onCleanup(() => {
    active = false
  })
  const result = await peerDetails(peer)
  if (active) details.value = result
})
</script>

<template>
  <span
    ref="root"
    class="peer"
    :class="{ 'peer-overview': overview }"
    :title="[info.name, info.alias].filter(Boolean).join(' · ')"
  >
    <ElAvatar :size="overview ? 38 : 23" :src="info.avatar || undefined" aria-hidden="true">
      {{ Array.from(info.name)[0] }}
    </ElAvatar>
    <span class="peer-content">
      <span class="peer-label">
        <span v-if="info.tag && !overview" class="peer-tag">{{ info.tag }}</span>
        <span class="peer-name" dir="auto">{{ info.name }}</span>
        <span v-if="info.alias" class="peer-alias" dir="auto">{{ info.alias }}</span>
      </span>
      <slot></slot>
    </span>
  </span>
</template>

<style scoped>
.peer,
.peer-label {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 100%;
  min-width: 0;
  overflow: hidden;
  line-height: 24px;
}
.peer-content,
.peer-overview {
  flex: 1;
  min-width: 0;
}
.peer-overview {
  gap: 12px;
  height: auto;
  line-height: 20px;
}
.peer-overview .peer-name {
  font-weight: 600;
}
.peer-overview .peer-label {
  height: auto;
}
.peer :deep(.el-avatar) {
  flex: none;
  font-size: 12px;
  color: var(--el-color-primary);
  background-color: var(--el-color-primary-light-9);
}
.peer-tag {
  flex: none;
  padding: 0 4px;
  font-size: 10px;
  font-weight: 600;
  line-height: 16px;
  color: var(--el-color-primary);
  background-color: var(--el-color-primary-light-9);
  border-radius: 4px;
}
.peer-name,
.peer-alias {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.peer-alias {
  max-width: 56%;
  font-size: 12px;
  font-weight: 400;
  color: var(--el-text-color-secondary);
}
</style>
