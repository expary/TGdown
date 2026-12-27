import { ref, watch, onUnmounted } from 'vue'
import type { Ref } from 'vue'
import { GetTgGroupAvatar } from '@/api/tglogin'
import type { TgChatItem } from '@/api/tglogin'

// Only the selected source is rendered with an avatar. Never attach base64
// data to the lists shared by the source and destination dropdowns.
export function useSourceAvatar(
  visible: Ref<boolean>,
  account: Ref<string>,
  selected: Readonly<Ref<TgChatItem | undefined>>
) {
  const avatar = ref<string>()
  const cache = new Map<string, string>()
  let generation = 0
  const clear = () => {
    generation++
    avatar.value = undefined
    cache.clear()
  }
  onUnmounted(clear)
  watch(
    visible,
    (open) => {
      if (!open) clear()
    },
    { flush: 'sync' }
  )
  watch([visible, account, selected, () => selected.value?.photo_id], async ([open, id, group]) => {
    const token = ++generation
    avatar.value = undefined
    if (!open || !id || !group?.photo_id) return
    const { peer_id, chat_type, photo_id } = group
    const key = [id, chat_type, peer_id, photo_id].join(':')
    const previous = cache.get(key)
    if (previous) {
      cache.delete(key)
      cache.set(key, previous)
      avatar.value = previous
      return
    }
    try {
      const { data } = await GetTgGroupAvatar({ id, peer_id, chat_type })
      if (
        !data ||
        token !== generation ||
        !visible.value ||
        id !== account.value ||
        group !== selected.value ||
        photo_id !== group.photo_id
      )
        return
      avatar.value = data
      cache.set(key, data)
      if (cache.size > 6) cache.delete(cache.keys().next().value!)
    } catch {
      // Avatar failures should never block task creation.
    }
  })
  return avatar
}
