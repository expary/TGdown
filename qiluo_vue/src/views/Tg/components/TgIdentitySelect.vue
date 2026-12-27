<script lang="ts">
import { GetTgProfile, GetTgGroupAvatar } from '@/api/tglogin'
import type { TgChatItem, TgProfile } from '@/api/tglogin'
import type { TgAccountType } from '@/api/tgaccount'

// Source and sender often open on the same account. Share only in-flight work,
// never retain a response outside the dialog or store the profile's phone.
type Identity = Omit<TgProfile, 'phone'>
const pending = new Map<string, Promise<Identity>>()
function lookup(key: string, id: string, group?: TgChatItem) {
  let request = pending.get(key)
  if (!request) {
    request = (
      group
        ? GetTgGroupAvatar({ id, peer_id: group.peer_id, chat_type: group.chat_type }).then(
            ({ data }) => ({ avatar_data_url: data })
          )
        : GetTgProfile({ id }).then(({ data }) => ({
            display_name: data?.display_name,
            username: data?.username,
            avatar_data_url: data?.avatar_data_url
          }))
    ).finally(() => pending.delete(key))
    pending.set(key, request)
  }
  return request
}
</script>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowReactive, watch } from 'vue'
import type { ObjectDirective } from 'vue'
import { ElAvatar, ElOption, ElSelect } from 'element-plus'
import { accountTitle } from '@/api/tgaccount/names'

const props = defineProps<{
  modelValue?: string | null
  accounts?: TgAccountType[]
  groups?: TgChatItem[]
  accountId?: string | null
}>()
const emit = defineEmits<{
  'update:modelValue': [value: string]
}>()
type Choice = {
  key: string
  value: string
  title: string
  id: string
  group?: TgChatItem
}
const options = computed<Choice[]>(() => {
  if (props.accounts)
    return props.accounts.map((account) => ({
      value: account.id,
      key: ['account', account.id, account.last_login_at].join(':'),
      title: accountTitle(account),
      id: account.id
    }))
  const id = props.accountId || ''
  return (props.groups || []).map((group) => ({
    value: group.peer_id + ':' + group.chat_type,
    key: ['group', id, group.chat_type, group.peer_id, group.photo_id].join(':'),
    title: group.title || group.username || group.peer_id,
    id,
    group
  }))
})
const byKey = computed(() => new Map(options.value.map((item) => [item.key, item])))
const selected = computed(() => options.value.find((item) => item.value === props.modelValue))
const identities = shallowReactive(new Map<string, Identity>())
const title = (item: Choice) => identities.get(item.key)?.display_name?.trim() || item.title
const handle = (item: Choice) => {
  const username = identities.get(item.key)?.username || item.group?.username
  if (!username) return ''
  const text = '@' + username.replace(/^@/, '')
  return title(item) === text ? '' : text
}
const avatar = (item: Choice) =>
  item.group?.avatar_data_url || identities.get(item.key)?.avatar_data_url || undefined
const initial = (item: Choice) => Array.from(title(item))[0] || '?'

// Only fetch the selected identity and currently visible menu rows. Queued
// work is recomputed on scroll, close and account changes, not accumulated.
const expanded = ref(false)
const visible = new Set<string>()
const loading = new Set<string>()
let active = true
const pump = () => {
  if (!active) return
  const preferred = selected.value?.key
  const wanted = preferred ? [preferred, ...visible] : visible
  for (const key of wanted) {
    if (loading.size >= 2) return
    const item = byKey.value.get(key)
    if (!item?.id || loading.has(key) || identities.has(key)) continue
    if (item.group && (!item.group.photo_id || item.group.avatar_data_url)) continue
    loading.add(key)
    lookup(key, item.id, item.group)
      .catch(() => ({ avatar_data_url: null }))
      .then((identity) => {
        if (!active || !byKey.value.has(key)) return
        identities.set(key, identity)
        if (identities.size > 32) {
          for (const old of identities.keys()) {
            if (old !== selected.value?.key && !visible.has(old)) {
              identities.delete(old)
              break
            }
          }
        }
      })
      .finally(() => {
        loading.delete(key)
        pump()
      })
  }
}
let observer: IntersectionObserver | undefined
const vVisible: ObjectDirective<HTMLElement> = {
  mounted(el) {
    if (typeof IntersectionObserver === 'undefined') return
    observer ??= new IntersectionObserver((entries) => {
      for (const entry of entries) {
        const key = (entry.target as HTMLElement).dataset.key!
        if (expanded.value && entry.isIntersecting) visible.add(key)
        else visible.delete(key)
      }
      pump()
    })
    observer.observe(el)
  },
  unmounted(el) {
    observer?.unobserve(el)
    visible.delete(el.dataset.key!)
  }
}
watch(selected, pump, { immediate: true })
const toggle = (open: boolean) => {
  expanded.value = open
  if (!open) visible.clear()
}
onBeforeUnmount(() => {
  active = false
  observer?.disconnect()
  visible.clear()
  identities.clear()
})
</script>

<template>
  <ElSelect
    :model-value="modelValue || ''"
    filterable
    @update:model-value="emit('update:modelValue', $event)"
    @visible-change="toggle"
  >
    <template #label="{ label }">
      <span v-if="selected" class="tg-identity">
        <ElAvatar aria-hidden="true" :key="selected.key" :size="22" :src="avatar(selected)">{{
          initial(selected)
        }}</ElAvatar>
        <span class="tg-identity__title">{{ title(selected) }}</span>
        <span v-if="handle(selected)" class="tg-identity__username">{{ handle(selected) }}</span>
      </span>
      <span v-else>{{ label }}</span>
    </template>
    <ElOption
      v-for="item in options"
      :key="item.key"
      :value="item.value"
      :label="[title(item), handle(item)].filter(Boolean).join(' ')"
    >
      <span v-if="expanded" v-visible :data-key="item.key" class="tg-identity">
        <ElAvatar aria-hidden="true" :size="22" :src="avatar(item)">{{ initial(item) }}</ElAvatar>
        <span class="tg-identity__title">{{ title(item) }}</span>
        <span v-if="handle(item)" class="tg-identity__username">{{ handle(item) }}</span>
      </span>
    </ElOption>
  </ElSelect>
</template>

<style scoped lang="less">
.tg-identity {
  display: flex;
  min-width: 0;
  height: 100%;
  gap: 8px;
  align-items: center;
  .el-avatar {
    flex: none;
    font-size: 12px;
    background: var(--el-color-primary-light-3);
  }
  &__title,
  &__username {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  &__username {
    color: var(--el-text-color-secondary);
    font-size: 12px;
  }
}
</style>
