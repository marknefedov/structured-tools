const ts = require('typescript')
const fs = require('node:fs')
const cp = require('node:child_process')
const assert = require('node:assert/strict')
const path = process.argv[2]
const original = cp.execFileSync('git',['show','HEAD:'+path],{encoding:'utf8'})
const text = fs.readFileSync(path,'utf8')
function parse(source) {return ts.createSourceFile(path, source, ts.ScriptTarget.Latest, true)}
function list(root,pred) {
  const found = []
  function walk(node) {if(pred(node)) found.push(node); ts.forEachChild(node, walk)}
  walk(root)
  return found
}
const tree = parse(text)
const anys = root => list(root,n => n.kind===ts.SyntaxKind.AnyKeyword).length
assert(anys(tree)<=anys(parse(original)))
assert((text.match(/@ts-(?:ignore|nocheck)/g)||[]).length <= (original.match(/@ts-(?:ignore|nocheck)/g)||[]).length)
const decl = name => list(tree,n => (ts.isVariableDeclaration(n)||ts.isFunctionDeclaration(n))&&n.name?.text===name)
function single(arr) {assert.equal(arr.length,1); return arr[0]}
const value = n => ts.isVariableDeclaration(n) ? n.initializer : n
const owner = value(single(decl('persistImpl'))).body
const helper = single(decl('resolveMigration'))
const hydrate = value(single(decl('hydrate')))
assert.equal(ts.isFunctionDeclaration(helper)?helper.parent:helper.parent.parent.parent,owner.body)
const fn = value(helper)
assert(ts.isFunctionLike(fn)&&!fn.modifiers?.some(t=>t.kind===ts.SyntaxKind.AsyncKeyword))
const properties = root => new Set(list(root,ts.isPropertyAccessExpression).map(n=>n.name.text))
const names=properties(fn)
for (const name of ['version','migrate','error']) assert(names.has(name), name)
assert(!names.has('merge'))
assert(properties(hydrate).has('merge') && !properties(hydrate).has('migrate'))
single(list(hydrate,n=>ts.isCallExpression(n)&&n.expression.name?.text==='then'&&n.arguments[0]?.text==='resolveMigration'))
