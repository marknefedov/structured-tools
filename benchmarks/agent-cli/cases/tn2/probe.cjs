const eq=require('node:assert/strict')
const { createStore }=require(process.argv[2]+'/vanilla.js')
const { persist }=require(process.argv[2]+'/middleware/persist.js')
function future() {
  let resolve,reject
  const p=new Promise((a,b)=>{resolve=a; reject=b})
  return {resolve,reject,p}
}
function make(read,opts={}) {
  const writes=[],done=[]
  const api=createStore(persist(()=>({count:0, local:9}), {
    name:'cart',version:2,
    storage:{getItem:read,setItem:(key,v)=>{writes.push([key,v])},removeItem(){}},
    onRehydrateStorage:()=> (v,e)=>done.push([v?.count,e]),
    ...opts,
  }))
  return {api,writes,done}
}
async function run(){
 const old={state:{count:5},version:0}
 const fresh={state:{count:31},version:2}
 const m=make(()=>old,{migrate:(v,version)=>{eq.equal(version,0);return {count:v.count+3}}})
 eq.deepEqual(m.api.getState(),{count:8,local:9})
 eq.equal(m.api.persist.hasHydrated(),true)
 eq.deepEqual(m.writes,[['cart',{state:{count:8,local:9},version:2}]])
 eq.deepEqual(m.done,[[8,undefined]])
 const no=make(()=>null)
 eq.equal(no.api.getState().count,0)
 eq.deepEqual(no.writes,[])
 const direct=make(()=>({state:{count:4}}),{migrate:()=>{throw Error()}})
 eq.equal(direct.api.getState().count,4)
 const fail=Error('bad data')
 const bad=make(()=>old,{migrate(){throw fail}})
 eq.deepEqual(bad.done,[[undefined,fail]])
 eq.equal(bad.api.persist.hasHydrated(),false)
 const previous=console.error
 const logged=[]
 console.error=(...args)=>logged.push(args)
 let absent
 try{absent=make(()=>old)}finally{console.error=previous}
 eq.equal(logged.length,1)
 eq.deepEqual(absent.done,[[0,undefined]])
 eq.deepEqual(absent.writes,[])
 const a=future()
 const changed=make(()=>a.p,{skipHydration:true,migrate:()=>({count:1})})
 const task=changed.api.persist.rehydrate()
 changed.api.persist.setOptions({version:3,migrate:(v,version)=>Promise.resolve({count:version+v.count+10})})
 a.resolve(old); await task
 eq.equal(changed.api.getState().count,15)
 eq.equal(changed.writes[0][1].version,3)
 const b=future()
 let reads=0
 const race=make(()=>reads++?fresh:old,{skipHydration:true,migrate:()=>b.p})
 const first=race.api.persist.rehydrate()
 await race.api.persist.rehydrate()
 b.resolve({count:1}); await first
 eq.deepEqual(race.done,[[31,undefined]])
 eq.equal(race.api.getState().count,31)
 eq.deepEqual(race.writes,[])
 const f=make(()=>old,{skipHydration:true,migrate:()=>Promise.reject(fail)})
 await f.api.persist.rehydrate()
 eq.deepEqual(f.done,[[undefined,fail]])
 eq.deepEqual(f.writes,[])
}
const timeout=setTimeout(()=>{throw Error('hydration did not settle')},3000)
run().then(()=>clearTimeout(timeout),e=>{clearTimeout(timeout);throw e})
