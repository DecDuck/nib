/**
 * nib-server's live connection (`/api/live`, a WebSocket signed in by the
 * session cookie): `onSync` runs whenever the library changes elsewhere (a
 * tablet synced, another tab), and after a reconnect, when changes may have
 * been missed. Reconnects with backoff. Browser only; call it in setup.
 */
export function useLive(onSync: () => void) {
  if (import.meta.server) {
    return
  }
  let socket: WebSocket | null = null
  let retry: ReturnType<typeof setTimeout> | undefined
  let delay = 1000
  let stopped = false
  let first = true

  function connect() {
    const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:'
    socket = new WebSocket(`${scheme}//${location.host}/api/live`)
    socket.onmessage = (event) => {
      let type: unknown
      try {
        type = JSON.parse(event.data).type
      } catch {
        return
      }
      if (type === 'hello') {
        delay = 1000
        // The page loaded its data already; after a reconnect, catch up.
        if (!first) onSync()
        first = false
      } else if (type === 'sync' || type === 'resync') {
        onSync()
      }
    }
    socket.onclose = () => {
      if (!stopped) {
        retry = setTimeout(connect, delay)
        delay = Math.min(delay * 2, 60_000)
      }
    }
  }

  onMounted(connect)
  onBeforeUnmount(() => {
    stopped = true
    clearTimeout(retry)
    socket?.close()
  })
}
