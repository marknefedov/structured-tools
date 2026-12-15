const a=require('node:assert/strict')
const { createStore }=require(process.argv[2]+'/vanilla.js')
const { subscribeWithSelector }=require(process.argv[2]+'/middleware/subscribeWithSelector.js')
function make(){return createStore(subscribeWithSelector(()=>({n:0,tag:'init'})))}
for(const api of [make(),createStore(()=>({n:0}))]){
 const events=[]
 let cancel
 api.subscribe((s,p)=>{
   events.push(['first',s.n,p.n])
   if(s.n===1){
     cancel()
     api.subscribe((u,t)=>events.push(['late',u.n,t.n]))
     api.setState({n:2})
   }
 })
 cancel=api.subscribe((s,p)=>events.push(['second',s.n,p.n]))
 api.setState({n:1})
 a.deepEqual(events,[['first',1,0],['first',2,1],['late',2,1],['late',2,0]])
}
{
 const api=make(),events=[]
 const stop=api.subscribe(x=>x.n,(v,p)=>{
   events.push([v,p])
   if (v===1&&events.length<6) {
     api.setState({tag:'other'})
     api.setState({n:2})
   }
 },{fireImmediately:true})
 api.setState({n:1})
 api.setState({n:2})
 api.setState({n:3})
 stop()
 api.setState({n:4})
 a.deepEqual(events,[[0,0],[1,0],[2,1],[3,2]])
}
{
 const api=make(),seen=[],comparisons=[]
 const selector=s=>({value:s.n,tag:s.tag})
 api.subscribe(selector,(v,p)=>seen.push([v.tag,p.tag]),{equalityFn:(p,v)=>{
   comparisons.push([p.tag,v.tag])
   return p.value>=v.value
 }})
 api.setState({tag:'silent'})
 api.setState({n:-2,tag:'older'})
 api.setState({n:1,tag:'new'})
 api.setState({n:1,tag:'quiet'})
 api.setState({n:2,tag:'next'})
 a.deepEqual(seen,[['new','init'],['next','new']])
 a.deepEqual(comparisons,[['init','silent'],['init','older'],['init','new'],['new','quiet'],['new','next']])
}
{
 const api=make(),seen=[]
 api.subscribe(x=>x.n,(n,p)=>{seen.push([n,p]);if(n===1)throw Error('abort')})
 a.throws(()=>api.setState({n:1}),/abort/)
 api.setState({n:2})
 api.setState({n:NaN}); api.setState({n:NaN})
 api.setState({n:0});api.setState({n:-0})
 a.deepEqual(seen,[[1,0],[2,1],[NaN,2],[0,NaN],[-0,0]])
}
