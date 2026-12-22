import subprocess,sys,shutil,os,re,time
t=sys.argv[1]; D=f"/home/claude/w/{t}/"; H=f"/root/.hold/big/hid/{t}/"
env=dict(os.environ,PATH="/opt/node24/bin:/usr/local/go/bin:/root/.cargo/bin:"+os.environ["PATH"],GOTOOLCHAIN="auto",COREPACK_ENABLE_DOWNLOAD_PROMPT="0",CI="1")
def sh(c,cwd=""):
    t0=time.time(); r=subprocess.run(c,shell=True,capture_output=True,text=True,cwd=D+cwd,env=env,errors="replace",stdin=subprocess.DEVNULL); return r.returncode,re.sub(r"\x1b\[[0-9;]*m","",r.stdout+r.stderr),time.time()-t0
C={
 'g1':[("","go test ./cmd/ate-setup/internal/config ./cmd/ate-setup/internal/steps ./cmd/ate-setup")],
 'g2':[("collector-builder/exporter/beaconjsonexporter","go test ./forwardfilterprocessor"),("pkg/asymptoteobserve","go test .")],
 'a1':[("","npx vitest run --project ui --maxWorkers 2 packages/core/src/Breadcrumbs/Breadcrumbs.test.tsx packages/core/src/NavMenu/NavHeadingMenu.test.tsx packages/core/src/TabList/__tests__/TabMenu.test.tsx packages/core/src/TopNav/TopNavMenu.test.tsx packages/core/src/DropdownMenu/DropdownMenu.test.tsx packages/core/src/ContextMenu/ContextMenu.test.tsx")],
 'o1':[("","npx vitest run --config config/vitest.config.ts src/main/antigravity/native-account src/main/runtime/rpc/methods/accounts/antigravity")],
 'p1':[("","/opt/dsa/bin/python -m pytest -q --no-header -p no:cacheprovider tests/test_agent_analysis_memory.py"),("","/opt/dsa/bin/python -m pytest -q --no-header -p no:cacheprovider $(ls tests/test_agent*.py tests/test_analysis_memory*.py tests/test_analysis_context_pack*.py tests/test_pipeline*.py 2>/dev/null | tr '\\n' ' ')")],
 'r1':[("","cargo test -p mdm-engine --test e2e -- $(cargo test -q -p mdm-engine --test e2e -- --list 2>/dev/null | sed -n 's/: test$//p' | grep -E 'famil|ipv[46]|only_a_403' | sed 's/^/--skip /' | tr '\n' ' ')"),("","cargo test -p mdm-engine --lib state::")],
}
for root,_,fs in os.walk(H):
    for f in fs:
        p=os.path.relpath(os.path.join(root,f),H); os.makedirs(os.path.dirname(D+p),exist_ok=True); shutil.copy(H+p,D+p)
ok=True
for cwd,c in C[t]:
    rc,o,s=sh(c,cwd); ok&=rc==0
    k=[l for l in o.splitlines() if re.search(r"^(ok|FAIL|---? FAIL|panic)|^\s*(Tests|Test Files)\s|FAIL |AssertionError|^error|test result|panicked|FAILED|passed|failed|\.go:\d+",l)]
    print("ok " if rc==0 else "BAD",c[:90],f"{s:.0f}s",*[x[:230] for x in k[:int(sys.argv[2]) if len(sys.argv)>2 else 14]],sep="\n   ")
print("PASS" if ok else "FAIL")
