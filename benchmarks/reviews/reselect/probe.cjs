// Run in development. Check the regression, a genuine warning, and a stable input.
const assert = require('node:assert/strict')
const { createSelector, lruMemoize } = require(process.argv[2])
const run = (input, memoizeOptions) => {
  const selector = createSelector([input], x => x.n * 2, {
    memoize: lruMemoize, memoizeOptions
  })
  let warnings = 0
  const warn = console.warn
  console.warn = message => {
    assert.match(message, /^An input selector returned a different result/)
    warnings++
  }
  try {
    assert.equal(selector({n: 2}), 4)
    return warnings
  } finally { console.warn = warn }
}
const copy = s => ({n: s.n})
const actual = [
  run(copy, {equalityCheck: (a, b) => a.n === b.n}),
  run(copy, {}), run(s => s, {})
]
console.log('warning counts for value-equal, unstable, stable inputs', actual)
assert.deepEqual(actual, [Number(process.argv[3]), 1, 0])
