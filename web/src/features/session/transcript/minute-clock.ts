import { getCurrentInstance, onBeforeUnmount, onMounted, readonly, ref, type Ref } from "vue"

const now = ref(Date.now())
const clock: Readonly<Ref<number>> = readonly(now)
let subscribers = 0
let timer: ReturnType<typeof setInterval> | undefined

function subscribe(): void {
  subscribers += 1
  if (subscribers !== 1) return
  now.value = Date.now()
  if (typeof window === "undefined") return
  timer = setInterval(() => { now.value = Date.now() }, 60_000)
}

function unsubscribe(): void {
  subscribers = Math.max(0, subscribers - 1)
  if (subscribers !== 0 || timer === undefined) return
  clearInterval(timer)
  timer = undefined
}

/**
 * One minute clock shared by every relative timestamp on screen: a single interval runs while at
 * least one mounted component subscribes, and stops when the last one unmounts.
 */
export function useMinuteClock(): Readonly<Ref<number>> {
  if (getCurrentInstance() === null) {
    subscribe()
  } else {
    onMounted(subscribe)
    onBeforeUnmount(unsubscribe)
  }
  return clock
}
