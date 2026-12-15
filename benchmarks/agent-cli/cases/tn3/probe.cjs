const a=require('node:assert/strict')
const {lruMemoize}=require(process.argv[2]+'/lruMemoize.js')
let serial=0
const calls=[]
const m=lruMemoize((key)=>({key,id:++serial}),{
  maxSize:3,
  resultEqualityCheck:(cached,fresh)=>{
    calls.push([cached.key,fresh.key])
    return fresh.key==='alias' && cached.key!=='ignore'
  }
})
const one=m('one')
const two=m('two')
const three=m('three')
a.equal(m('one'),one)
calls.length=0
a.equal(m('alias'),one)
a.deepEqual(calls,[['one','alias']])
a.equal(m('three'),three)
a.equal(m('one'),one)
a.notEqual(m('two'),two)
a.equal(m.resultsCount(),4)
a.equal(serial,5)
for (const maxSize of [1,2,4]) {
  const compared=[]
  let index=0
  const match=lruMemoize(key=>({key,serial:++index}),{
    maxSize,
    resultEqualityCheck:(prev,next)=>{
      if(next.key!=='new')return false
      if(compared.length===0)match.clearCache()
      compared.push(prev.key)
      return prev.key===0
    }
  })
  const zero=match(0)
  for(let i=1;i<maxSize;i++)match(i)
  a.equal(match('new'),zero)
  a.deepEqual(compared,Array.from({length:maxSize},(_,i)=>maxSize-i-1))
  a.equal(match.resultsCount(),0)
  a.equal(match('new'),zero)
  a.equal(index,maxSize+1)
  a.notEqual(match(0),zero)
  a.equal(match.resultsCount(),1)
  const reset=lruMemoize(key=>({key}),{maxSize,resultEqualityCheck:()=>{reset.resetResultsCount();return true}})
  const first=reset(1)
  a.equal(reset(2),first)
  a.equal(reset.resultsCount(),0)
}
let tries=0
const test=lruMemoize((...args)=>{
  tries++
  if(args[0]==='fail')throw Error('rethrow')
  return undefined
},{maxSize:3})
test(1);test(1);test(1,undefined);test(1);test()
a.equal(tries,3)
a.throws(()=>test('fail'),/rethrow/)
a.throws(()=>test('fail'),/rethrow/)
a.equal(tries,5)
a.equal(test.resultsCount(),3)
