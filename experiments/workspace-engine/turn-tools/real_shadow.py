"""Run the actual SDK public subscription tests against each pinned candidate."""
import ast
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import uuid

start = time.monotonic()
job = Path(sys.argv[1]).resolve(strict=True)
assert job.parent == Path("/data/traceforge/node/shadow") and job.suffix == ".job"
spec = json.loads(job.read_bytes())
assert spec["workspace"] == "8de13161-6576-4fa9-b2b3-aa6a4a502dd3"
assert hashlib.sha256(json.dumps(spec,sort_keys=True,separators=(',',':')).encode()).hexdigest()==job.stem
cases = {}
sdk = 'python/sdk/'
bases = set()
contracts = {}
python = '/opt/traceforge-deploy/agent-venv/bin/python'
for tid,entry in spec["members"].items():
    assert str(uuid.UUID(tid)) == tid
    repo, = entry["repositories"]
    assert repo["path"] == 'deepseek-harness-1226'
    root = Path('/data/traceforge/tasks')/tid/repo["path"]
    bases.add(repo["base"])
    inputs = {}
    for name,blob in repo["changes"].items():
        assert re.fullmatch(r'python/sdk/(?:src/deepseek_harness/|docs/|tests/)?[\w.-]+\.(?:py|md|yaml)',name)
        source = root/name
        assert source.resolve(strict=True)==source and source.stat().st_size<1_000_000
        data = source.read_bytes()
        assert hashlib.sha256(data).hexdigest()==blob[0] and not blob[1]
        inputs[name]=data
        if name.startswith(sdk+'tests/test_session_subscription_'):
            selected = [n for n in ast.parse(data).body if isinstance(n,ast.FunctionDef) and n.name.startswith('test_session_subscription_')]
            assert selected
            contracts[tid] = 'from __future__ import annotations\nimport pytest\nfrom deepseek_harness import HarnessClient, Notification\n'+ '\n\n'.join(ast.unparse(n) for n in selected)
    cases[tid]=inputs
base,=bases
assert len(cases)==2 and set(cases)==set(contracts) and re.fullmatch('[a-f0-9]{40}',base)
total=0
for tid, files in cases.items():
    with tempfile.TemporaryDirectory(dir='/data/traceforge',prefix='r1-verify-') as d:
        path=Path(d)
        env=dict(LANG="C.UTF-8",PATH='/opt/traceforge-deploy/git/bin:/usr/bin:/bin',HOME=d,TMPDIR=d,
                 PYTHONDONTWRITEBYTECODE='1',PYTEST_DISABLE_PLUGIN_AUTOLOAD='1',
                 PYTHONPATH=d+'/python/sdk/src:'+str(Path(__file__).parent/'deps'))
        def run(*args,folder=path,check=True):
            return subprocess.run(args,cwd=folder,check=check,timeout=55,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
        run('git','--git-dir=/data/traceforge/repos/deepseek-harness.git','archive','--output='+d+'/sdk.tar',base,'python/sdk')
        import tarfile
        with tarfile.open(path/'sdk.tar') as pack:
            for f in pack:
                if f.isdir(): continue
                assert f.isreg() and f.name.startswith(sdk) and '..' not in Path(f.name).parts
                target=path/f.name
                target.parent.mkdir(parents=True,exist_ok=True)
                target.write_bytes(pack.extractfile(f).read())
        for name,data in files.items():
            (path/name).parent.mkdir(parents=True,exist_ok=True)
            (path/name).write_bytes(data)
        for member,test in contracts.items():
            (path/('test_'+member[:6]+'.py')).write_text(test)
        run(python,'-m','hatchling','build','-t','wheel','-d',d+'/dist',folder=path/sdk)
        res=run(python,'-m','pytest','-q','-o','addopts=','-p','no:cacheprovider','--tb=line',*sorted(path.glob('test_*.py')),check=False)
        out=res.stdout.decode(errors='replace')
        assert res.returncode in (0,1) and re.search(r'\d+ passed',out),out[-300:]
        bad=re.findall(r'FAILED .*::(test_[a-z_]+)',out)
        assert len(bad)==out.count('FAILED ') and bool(bad)==bool(res.returncode)
        assert 'NameError' not in out and 'ImportError' not in out
        total+=len(bad)
        print(json.dumps(dict(t=time.time_ns()//1_000_000,phase="shadow",version=job.stem,
                              candidate=tid,failed=bad,stats=out.splitlines()[-1][:95])),flush=True)
report=dict(version=job.stem,status='failed' if total else 'passed',summary=f'两份 SDK 分别构建，交叉运行双方真实订阅行为用例。共 {total} 项失败。'+('子会话等于根时，父链缺失或跨树的事件有一方要求投递、另一方要求拒收。' if total else ''),elapsed_ms=round(1000*(time.monotonic()-start)))
tmp=job.with_suffix('.pending')
tmp.write_text(json.dumps(report,ensure_ascii=False))
tmp.replace(job.with_suffix('.result'))
