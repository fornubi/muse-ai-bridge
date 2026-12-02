/// Theme switch with the KoperTrack paint-spill animation: the new theme
/// expands as a circle from the last pointerdown position, using the View
/// Transitions API (700 ms). Instant fallback when unsupported, on
/// reduced-motion, or during SSR. Color changes run inside a short 300 ms
/// transition window (see `.theme-color-animating` in main.css).

let lastPointerPosition: { x: number, y: number } | null = null
let pointerListenerAttached = false
let colorTransitionTimer: ReturnType<typeof setTimeout> | null = null

function ensurePointerTracking() {
  if (pointerListenerAttached || !import.meta.client) return
  pointerListenerAttached = true
  window.addEventListener('pointerdown', (event: PointerEvent) => {
    lastPointerPosition = { x: event.clientX, y: event.clientY }
  }, { passive: true })
}

function themePaintOrigin(event?: Event): { x: number, y: number } {
  if (event instanceof MouseEvent && (event.clientX !== 0 || event.clientY !== 0)) {
    return { x: event.clientX, y: event.clientY }
  }
  // Keyboard activation has no click coordinates: the focused element
  // itself is the best origin, ahead of any stale pointer position.
  if (event instanceof KeyboardEvent) {
    const target = (event.target as HTMLElement | null) ?? null
    const rect = target?.getBoundingClientRect?.()
    if (rect) {
      return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }
    }
  }
  if (lastPointerPosition) {
    return lastPointerPosition
  }
  const target = (event?.target as HTMLElement | null) ?? null
  const rect = target?.getBoundingClientRect?.()
  if (rect) {
    return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }
  }
  return { x: window.innerWidth / 2, y: window.innerHeight / 2 }
}

function withColorTransition(run: () => void): void {
  if (typeof document === 'undefined') {
    run()
    return
  }
  document.documentElement.classList.add('theme-color-animating')
  run()
  if (colorTransitionTimer) {
    clearTimeout(colorTransitionTimer)
  }
  colorTransitionTimer = setTimeout(() => {
    document.documentElement.classList.remove('theme-color-animating')
  }, 400)
}

export function useThemePaint() {
  const colorMode = useColorMode()
  // Local equivalent of VueUse `useMounted`: true once mounted. Kept local
  // so the UI does not depend on @vueuse/core for a single helper.
  const mounted = ref(false)
  onMounted(() => { mounted.value = true })

  const isDark = computed(() => mounted.value && colorMode.value === 'dark')

  function applyThemePainted(event: Event | undefined, dark: boolean): void {
    if (colorMode.value === (dark ? 'dark' : 'light')) {
      return
    }
    const apply = () => {
      withColorTransition(() => {
        colorMode.preference = dark ? 'dark' : 'light'
      })
    }
    if (!import.meta.client) {
      apply()
      return
    }
    const doc = document as Document & {
      startViewTransition?: (callback: () => void) => { ready: Promise<void> }
    }
    const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    if (typeof doc.startViewTransition !== 'function' || prefersReducedMotion) {
      apply()
      return
    }
    const { x, y } = themePaintOrigin(event)
    const endRadius = Math.hypot(
      Math.max(x, window.innerWidth - x),
      Math.max(y, window.innerHeight - y)
    )
    const transition = doc.startViewTransition(apply)
    transition.ready.then(() => {
      document.documentElement.animate(
        {
          clipPath: [
            `circle(0px at ${x}px ${y}px)`,
            `circle(${endRadius}px at ${x}px ${y}px)`
          ]
        },
        {
          duration: 700,
          easing: 'ease-in-out',
          pseudoElement: '::view-transition-new(root)'
        }
      )
    }).catch(() => {
      // Transition aborted after the theme was already applied.
    })
  }

  function toggleThemePainted(event?: Event): void {
    ensurePointerTracking()
    applyThemePainted(event, colorMode.value !== 'dark')
  }

  return { isDark, applyThemePainted, toggleThemePainted }
}
