import { createStore, type StoreApi } from './src/vanilla.ts'
import { subscribeWithSelector } from './src/middleware/subscribeWithSelector.ts'
import { persist } from './src/middleware/persist.ts'

type Exact<A, B> = (<T>() => T extends A ? 1 : 2) extends
  (<T>() => T extends B ? 1 : 2) ? true : false
declare function expectTrue<T extends true>(): void
type State = { n: number; label: string }
const init = () => ({ n: 1, label: 'ready' })
const signal = new AbortController().signal
const plain: StoreApi<State> = createStore(init)
const enhanced = createStore(subscribeWithSelector(init))
const plainOff = plain.subscribe((state, prev) => {
  expectTrue<Exact<typeof state, State>>()
  expectTrue<Exact<typeof prev, State>>()
}, { signal })
expectTrue<Exact<typeof plainOff, () => void>>()
plain.subscribe(() => {}, {})
const enhancedOff = enhanced.subscribe((state, prev) => {
  expectTrue<Exact<typeof state, State>>()
  expectTrue<Exact<typeof prev, State>>()
}, { signal })
expectTrue<Exact<typeof enhancedOff, () => void>>()
const selectedOff = enhanced.subscribe(
  state => state.n,
  (slice, previous) => {
    expectTrue<Exact<typeof slice, number>>()
    expectTrue<Exact<typeof previous, number>>()
  },
  {
    signal,
    fireImmediately: true,
    equalityFn: (a, b) => {
      expectTrue<Exact<typeof a, number>>()
      expectTrue<Exact<typeof b, number>>()
      return a === b
    },
  },
)
expectTrue<Exact<typeof selectedOff, () => void>>()
enhanced.subscribe((s) => s.label, (next, prev) => {
  expectTrue<Exact<typeof next, string>>()
  expectTrue<Exact<typeof prev, string>>()
})
const combined = createStore<State>()(persist(subscribeWithSelector(init), { name: 'testing' }))
combined.subscribe((s) => s.label, (value) => value.toUpperCase(), { signal })
combined.subscribe((s, prev) => s.n - prev.n, { signal })
const acceptsStore: StoreApi<State> = combined
const legacy: (callback: () => void) => () => void = acceptsStore.subscribe
legacy(() => {})()
// @ts-expect-error a signal must be an AbortSignal
plain.subscribe(() => {}, { signal: 123 })
// @ts-expect-error cannot pass a controller instead of its signal
enhanced.subscribe(() => {}, { signal: new AbortController() })
// @ts-expect-error the selector overload also requires an AbortSignal
enhanced.subscribe((s) => s.n, () => {}, { signal: 'abort' })
// @ts-expect-error a listener for a numeric slice cannot require a string
enhanced.subscribe((s) => s.n, (value: string) => value, { signal })
