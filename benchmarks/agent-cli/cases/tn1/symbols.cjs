// Derive identifiers by declaration location with a TypeScript Program, not the LSP.
const ts=require('typescript'),path=require('path')
const root=process.cwd(), project=process.argv[2], config=path.join(root,project,'tsconfig.json')
const json=ts.readConfigFile(config,ts.sys.readFile).config
const cfg=ts.parseJsonConfigFileContent(json,ts.sys,path.dirname(config))
const program=ts.createProgram(cfg.fileNames,cfg.options)
const checker=program.getTypeChecker()
const targets=process.argv.slice(3)
let result={}
for(const target of targets) result[target]=[]
for(const source of program.getSourceFiles()){
 const file=path.relative(root,source.fileName)
 if(!file.startsWith(project+'/src/'))continue
 function walk(node){
  if(ts.isIdentifier(node)){
   let s=checker.getSymbolAtLocation(node)
   if(s && s.flags&ts.SymbolFlags.Alias)s=checker.getAliasedSymbol(s)
   for(const decl of (s?.declarations||[])){
    let owner=decl.parent
    if(ts.isVariableDeclaration(decl))owner=decl.parent.parent.parent.parent
    const key=(owner?.name?.text||'')+'.'+node.text
    if(!targets.includes(key))continue
    let pos=source.getLineAndCharacterOfPosition(node.getStart())
    result[key].push({File:file,Line:pos.line+1,Col:pos.character+1,Def:decl.name===node,Source:path.relative(root,decl.getSourceFile().fileName)})
   }
  }
  ts.forEachChild(node,walk)
 }
 walk(source)
}
console.log(JSON.stringify(result))
