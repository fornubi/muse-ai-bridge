/// Connection status (dot + text) shown in the header: a single shared
/// 10s poller for the whole app, no matter how many Navbars mount.
import type { BridgeStatus } from '~/composables/useBridge'

let connectionTimer: ReturnType<typeof setInterval> | undefined

export function useConnectionStatus() {
  const connectionKind = useState<'ok' | 'warn' | 'bad' | ''>('bridge-conn-kind', () => '')
  const connectionText = useState<string>('bridge-conn-text', () => 'Belum terhubung')
  const { key } = useBridgeKey()

  const connectionDotClass = computed(() => {
    if (connectionKind.value === 'ok') return 'bg-success'
    if (connectionKind.value === 'warn') return 'bg-warning'
    if (connectionKind.value === 'bad') return 'bg-error'
    return 'bg-muted'
  })

  async function checkConnection() {
    if (!key.value) {
      connectionKind.value = ''
      connectionText.value = 'Masukkan kunci untuk terhubung'
      return
    }
    try {
      const s = await bridgeFetch<BridgeStatus>('/api/status')
      if (!s.browser_ready && s.browser_error) {
        connectionKind.value = 'bad'
        connectionText.value = 'Browser gagal start'
      } else if (!s.browser_ready) {
        connectionKind.value = 'warn'
        connectionText.value = 'Browser sedang start...'
      } else {
        connectionKind.value = 'ok'
        connectionText.value = 'Terhubung'
      }
    } catch (error) {
      connectionKind.value = 'bad'
      connectionText.value = (error as { status?: number }).status === 401 ? 'Kunci salah' : 'Server tidak terjangkau'
    }
  }

  /// Start the 10s poller once (safe to call from every Navbar mount).
  function ensureConnectionWatch() {
    if (connectionTimer !== undefined) return
    void checkConnection()
    connectionTimer = setInterval(() => { void checkConnection() }, 10000)
  }

  return { connectionKind, connectionText, connectionDotClass, checkConnection, ensureConnectionWatch }
}
