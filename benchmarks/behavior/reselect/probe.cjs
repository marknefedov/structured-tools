const assert = require('node:assert/strict')

function exercise(library, id) {
  const {
    createSelector, createStructuredSelector, lruMemoize, weakMapMemoize,
    setGlobalDevModeChecks
  } = library
  setGlobalDevModeChecks({
    identityFunctionCheck: 'never',
    inputStabilityCheck: [4, 9].includes(id) ? 'always' : 'never'
  })

  switch (id) {
    case 1: {
      const pairs = []
      const memo = lruMemoize((...xs) => xs, (left, right) => {
        pairs.push([left, right])
        return left === right
      })
      const empty = memo()
      assert.equal(memo(), empty)
      const initial = memo(1, 2, 3)
      assert.equal(memo(1, 2, 3), initial)
      assert.deepEqual(memo(1, 0, 7), [1, 0, 7])
      assert.deepEqual(pairs, [[1, 1], [2, 2], [3, 3], [1, 1], [2, 0]])
      return
    }
    case 2: {
      const getName = state => state.name
      const select = createStructuredSelector({
        name: getName, displayName: getName, size: s => s.name.length
      })
      assert.deepEqual(select({ name: 'Ada' }), {
        name: 'Ada', displayName: 'Ada', size: 3
      })
      return
    }
    case 3: {
      const memo = lruMemoize(key => ({ key }), { maxSize: 3 })
      const first = memo('A')
      memo('B')
      const third = memo('C')
      assert.equal(memo('A'), first)
      memo('D')
      assert.equal(memo('C'), third)
      assert.equal(memo.resultsCount(), 4)
      return
    }
    case 4: {
      const seen = []
      const state = { name: 'Ada' }
      const collect = (s, n) => {
        seen.push([s, n])
        return n
      }
      const select = createSelector([s => s.name, collect], (name, n) => name.repeat(n))
      const original = console.warn
      console.warn = () => assert.fail('Stable selector inputs triggered a warning')
      try {
        assert.equal(select(state, 2), 'AdaAda')
        assert.deepEqual(seen, [[state, 2], [state, 2]])
      } finally {
        console.warn = original
      }
      return
    }
    case 5: {
      const memo = lruMemoize(id => ({ id }), {
        resultEqualityCheck(a, b) {
          if (b.id === 3) memo(2)
          return a.id % 2 === b.id % 2
        }
      })
      const odd = memo(1)
      assert.equal(memo(3), odd)
      return
    }
    case 6: {
      const select = createSelector([s => s.row], row => row.id, {
        memoize: lruMemoize,
        argsMemoize: lruMemoize,
        memoizeOptions: { equalityCheck: (a, b) => a.id === b.id }
      })
      assert.equal(select({ row: { id: 1 } }), 1)
      assert.equal(select({ row: { id: 2 } }), 2)
      return
    }
    case 7: {
      const getName = state => state.name
      const select = createStructuredSelector({
        name: getName, 5: s => s.id, label: getName, extra: s => s.extra
      })
      const first = select({ id: 0, name: 'Ada' })
      assert.deepEqual(first, { 5: 0, name: 'Ada', label: 'Ada', extra: undefined })
      assert.equal(select({ id: 0, name: 'Ada' }), first)
      assert.notEqual(select({ id: 1, name: 'Ada' }), first)
      return
    }
    case 8: {
      const memo = weakMapMemoize((n, ref) => ({ n, ref }), { maxSize: 1 })
      const ref = {}
      const initial = memo(1, ref)
      memo(2, ref)
      assert.notEqual(memo(1, ref), initial)
      assert.equal(memo.resultsCount(), 3)
      return
    }
    case 9: {
      const warnings = []
      const original = console.warn
      console.warn = (...args) => warnings.push(args)
      try {
        createSelector([s => s.row], row => row.id)({ row: { id: 2 } })
        assert.equal(warnings.length, 0)
        createSelector([s => ({ ...s.row })], row => row.id)({ row: { id: 2 } })
        assert.equal(warnings.length, 1)
        assert.match(warnings[0][0], /input selector returned a different result/)
      } finally {
        console.warn = original
      }
      return
    }
    case 10: {
      class Options {
        equalityCheck(left, right) { return left.id === right.id }
      }
      const select = createSelector([s => s.row], row => ({ id: row.id }), {
        memoize: lruMemoize, memoizeOptions: new Options()
      })
      const first = select({ row: { id: 1 } })
      assert.equal(select({ row: { id: 1 } }), first)
      assert.equal(select.recomputations(), 1)
      return
    }
    default:
      throw new Error('Expected a case number from 1 to 10')
  }
}

try {
  exercise(require(process.argv[2]), Number(process.argv[3]))
} catch (error) {
  console.error(error)
  process.exitCode = error instanceof assert.AssertionError ? 1 : 2
}
