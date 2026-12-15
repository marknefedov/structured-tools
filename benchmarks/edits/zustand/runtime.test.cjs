const test = require('node:test')
const assert = require('node:assert/strict')
const { getEventListeners } = require('node:events')
const { createStore } = require('./out/src/vanilla.js')
const { subscribeWithSelector } = require('./out/src/middleware/subscribeWithSelector.js')
const { persist } = require('./out/src/middleware/persist.js')
const initial = () => ({ n: 1, label: 'one' })
const make = () => createStore(subscribeWithSelector(initial))
const count = signal => getEventListeners(signal, 'abort').length
const whole = (store, cb, options) => store.subscribe(cb, options)
const selected = (store, cb, options) => store.subscribe(s => s.n, cb, options)

for (const [label, create, listen, asValue] of [
  ['vanilla', () => createStore(initial), whole, s => s.n],
  ['enhanced whole', make, whole, s => s.n],
  ['slice', make, selected, s => s],
]) {
  test(label + ' cancels synchronously and preserves previous values', () => {
    const store = create()
    const c = new AbortController()
    const log = []
    const off = listen(store, (s, p) => log.push([asValue(s), asValue(p)]), { signal: c.signal })
    store.setState({ n: 2 })
    c.abort()
    assert.equal(count(c.signal), 0)
    store.setState({ n: 3 })
    off()
    off()
    assert.deepEqual(log, [[2, 1]])
  })
  test(label + ' manual unsubscribe detaches the abort handler', () => {
    const store = create()
    const c = new AbortController()
    const off = listen(store, () => assert.fail('still subscribed'), { signal: c.signal })
    off()
    off()
    assert.equal(count(c.signal), 0)
    store.setState({ n: 2 })
    c.abort()
    off()
  })
  test(label + ' ignores an already aborted signal', () => {
    const store = create()
    const c = new AbortController()
    c.abort()
    const off = listen(store, () => assert.fail('already aborted'), { signal: c.signal })
    store.setState({ n: 2 })
    assert.equal(count(c.signal), 0)
    off()
    off()
  })
  test(label + ' isolates registrations of a reused callback', () => {
    const store = create()
    const a = new AbortController(), b = new AbortController()
    let calls = 0
    const cb = () => calls++
    const offA = listen(store, cb, { signal: a.signal })
    const offB = listen(store, cb, { signal: b.signal })
    const offLegacy = listen(store, cb, undefined)
    store.setState({ n: 2 })
    assert.equal(calls, 3)
    a.abort()
    offA()
    store.setState({ n: 3 })
    assert.equal(calls, 5)
    offLegacy()
    store.setState({ n: 4 })
    assert.equal(calls, 6)
    b.abort()
    store.setState({ n: 5 })
    assert.equal(calls, 6)
    offB()
  })
}
test('pre-aborted selector does no work, including fireImmediately', () => {
  const store = make()
  const fail = () => assert.fail('user code ran')
  const off = store.subscribe(fail, fail, { signal: AbortSignal.abort(), fireImmediately: true, equalityFn: fail })
  store.setState({ n: 2 })
  off()
})
test('abort inside fireImmediately leaves no live selector', () => {
  const store = make()
  const c = new AbortController()
  let reads = 0
  const log = []
  const off = store.subscribe(
    s => { reads++; return s.n },
    (s,p) => { log.push([s,p]); c.abort() },
    { fireImmediately: true, signal: c.signal },
  )
  store.setState({ n: 2 })
  assert.deepEqual(log, [[1,1]])
  assert.equal(reads, 1)
  assert.equal(count(c.signal), 0)
  off()
})
test('mixed subscriptions share a signal, unrelated subscriptions survive', () => {
  const store = make()
  const c = new AbortController()
  const options = Object.freeze({ signal: c.signal })
  const log = []
  store.subscribe(s => log.push('w' + s.n), options)
  store.subscribe(s => s.n, n => log.push('s' + n), options)
  store.subscribe(s => log.push('l' + s.n))
  store.setState({ n: 2 })
  c.abort()
  store.setState({ n: 3 })
  assert.deepEqual(log, ['w2', 's2', 'l2', 'l3'])
  assert.equal(count(c.signal), 0)
})
test('aborting in a listener cancels later deliveries in the same dispatch', () => {
  const store = make()
  const c = new AbortController()
  store.subscribe(() => c.abort())
  store.subscribe(s => s.n, () => assert.fail(), { signal: c.signal })
  store.setState({ n: 2 })
})
test('legacy identity, deduplication and selector equality remain intact', () => {
  const store = make()
  const log = []
  let calls = 0
  const cb = () => calls++
  store.subscribe(cb)
  store.subscribe(cb)
  store.subscribe(s => s.n, (n, p) => log.push([n,p]), {
    equalityFn: (a, b) => Math.abs(a-b) < 2,
    fireImmediately: true
  })
  store.setState(store.getState())
  store.setState({ n: 2 })
  store.setState({ n: 3 })
  assert.deepEqual(log, [[1,1],[3,1]])
  assert.equal(calls, 2)
})
test('custom equality, immediate delivery and cancellation compose with persist', () => {
  const c = new AbortController()
  const log = []
  let reads = 0
  const storage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
  const store = createStore(subscribeWithSelector(persist(initial, { storage, name: 'x' })))
  store.subscribe(s => { reads++; return s.n }, (n,p) => log.push([n,p]), {
    equalityFn: (a, b) => Math.abs(a-b) < 2,
    fireImmediately: true, signal: c.signal
  })
  store.setState({ n: 2 })
  store.setState({ n: 3 })
  c.abort()
  const atAbort = reads
  store.setState({ n: 5 })
  assert.equal(reads, atAbort)
  assert.deepEqual(log, [[1,1],[3,1]])
})
