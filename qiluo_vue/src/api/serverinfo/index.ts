import { EventSourcePolyfill } from 'event-source-polyfill'
import { onActivated, onBeforeUnmount, onDeactivated, onMounted, ref } from 'vue'
import { PATH_URL } from '@/axios/service'
import { useUserStoreWithOut } from '@/store/modules/user'

export enum ServerInfoApi {
  server_update = '/sys/serverinfo/server_update',
  trends = '/sys/serverinfo/server_update?trends=true'
}

type StreamStatus = 'connecting' | 'online' | 'offline' | 'denied'

export const useSSE = (url: string, onSample?: (data: string, first: boolean) => boolean) => {
  const data = ref<string | null>(null)
  const status = ref<StreamStatus>('connecting')
  const userStore = useUserStoreWithOut()
  let active = false
  let stream: EventSource | undefined
  let timer: number | undefined
  let delay = 2000

  function close() {
    window.clearTimeout(timer)
    stream?.close()
    stream = undefined
  }

  function unavailable(code?: number) {
    close()
    // The application's API permission middleware also returns 404 on denial.
    if (code === 401 || code === 403 || code === 404) {
      status.value = 'denied'
      return
    }
    status.value = 'offline'
    timer = window.setTimeout(connect, delay)
    delay = Math.min(delay * 2, 30000)
  }

  function connect() {
    close()
    if (!active || document.hidden) return
    status.value = 'connecting'
    let first = true
    const source: EventSource = new EventSourcePolyfill(PATH_URL + url, {
      headers: { Authorization: userStore.getTokenType + ' ' + userStore.getToken }
    })
    stream = source
    // A proxy can keep the socket open without forwarding any samples.
    timer = window.setTimeout(unavailable, 12000)
    source.onmessage = (event) => {
      if (stream !== source) return
      if (onSample && !onSample(event.data, first)) return unavailable()
      data.value = event.data
      first = false
      delay = 2000
      status.value = 'online'
      window.clearTimeout(timer)
      timer = window.setTimeout(unavailable, 12000)
    }
    source.onerror = (event) => {
      if (stream === source) unavailable((event as Event & { status?: number }).status)
    }
  }

  function onVisibilityChange() {
    if (document.hidden) close()
    else if (status.value !== 'denied') connect()
  }
  function activate() {
    if (active) return
    active = true
    document.addEventListener('visibilitychange', onVisibilityChange)
    connect()
  }
  function deactivate() {
    active = false
    document.removeEventListener('visibilitychange', onVisibilityChange)
    close()
  }
  onMounted(activate)
  onActivated(activate)
  onDeactivated(deactivate)
  onBeforeUnmount(deactivate)
  return { data, status, retry: connect }
}
