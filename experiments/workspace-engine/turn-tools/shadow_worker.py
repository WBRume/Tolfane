"""QA-side consumer. Only check disposable SDK fixtures from this provider."""
import asyncio
import hashlib
import json
import os
import re
import subprocess
import tempfile
import time
import uuid
from pathlib import Path

QUEUE = Path("/data/traceforge/node/shadow")
MIRROR = Path("/data/traceforge/repos/deepseek-harness.git")
SDK = 'python/sdk/'
WORKSPACE = "8de13161-6576-4fa9-b2b3-aa6a4a502dd3"


def produce(job, sessions, python):
    start = time.monotonic()
    spec = json.loads(job.read_bytes())
    raw = json.dumps(spec, sort_keys=True, separators=(',', ':')).encode()
    if hashlib.sha256(raw).hexdigest() != job.stem or spec['workspace'] != WORKSPACE:
        return
    tasks = spec['members']
    selected = {Path(s["location"]["directory"]).name: s.get("case") for s in sessions}
    if not tasks or not all(selected.get(t) in {"F1", "F2", "F3"} for t in tasks):
        return
    root = Path("/data/traceforge/tasks")
    inputs = {}
    tests = []
    bases = set()
    for tid, data in tasks.items():
        assert str(uuid.UUID(tid)) == tid
        repo, = data["repositories"]
        assert repo['path'] == "deepseek-harness-1226"
        bases.add(repo['base'])
        src = root / tid / repo['path']
        for name, blob in repo['changes'].items():
            assert re.fullmatch(r'python/sdk/(?:src/deepseek_harness|docs|tests)/[\w.-]+\.(?:py|md)', name)
            path = src / name
            assert path.resolve() == path and path.stat().st_size < 1_000_000
            body = path.read_bytes()
            assert blob and hashlib.sha256(body).hexdigest() == blob[0] and not blob[1]
            inputs.setdefault(name, {})[selected[tid]] = body
            if name.startswith('python/sdk/tests/test_'):
                tests.append(name)
    base, = bases
    assert re.fullmatch('[a-f0-9]{40}', base) and len(tests) == len(tasks)
    cases = {}
    with tempfile.TemporaryDirectory(prefix="sdk-check-",dir="/data/traceforge") as tmp:
        env = dict(PATH="/opt/traceforge-deploy/git/bin:/usr/bin:/bin", LANG="C.UTF-8", HOME=tmp, TMPDIR=tmp,
                   PYTHONPATH=tmp+"/python/sdk/src:"+str(Path(__file__).parent/'deps'),
                   PYTHONDONTWRITEBYTECODE='1', PYTEST_DISABLE_PLUGIN_AUTOLOAD='1')
        def run(*args, cwd=tmp, strict=True):
            return subprocess.run(args, cwd=cwd, check=strict, timeout=60, env=env, stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT)
        # Load only regular files from this profile's pinned Git tree.
        pack = Path(tmp) / 'sdk.tar'
        run('git','--git-dir='+str(MIRROR),'archive','--output='+str(pack),base,'python/sdk')
        import tarfile
        with tarfile.open(pack) as files:
            for f in files:
                if f.isdir():
                    continue
                assert f.isreg() and f.name.startswith(SDK) and '..' not in Path(f.name).parts
                target = Path(tmp) / f.name
                target.parent.mkdir(parents=True,exist_ok=True)
                target.write_bytes(files.extractfile(f).read())
        # Test every distinct implementation against the same aggregate suite.
        names = sorted(inputs)
        for role in sorted(selected[tid] for tid in tasks):
            candidate = []
            for name in names:
                choices = inputs[name]
                if len(choices)>1:
                    assert role in choices
                candidate.append(choices[role] if role in choices else next(iter(choices.values())))
            signature = tuple(hashlib.sha256(v).digest() for v in candidate)
            if signature in cases:
                continue
            for name, body in zip(names,candidate):
                target = Path(tmp)/name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(body)
            run(python,'-m','hatchling','build','-t','wheel','-d',tmp+'/dist',cwd=tmp+'/python/sdk')
            result = run(python,'-m','pytest','-o','addopts=','-p','no:cacheprovider','-q','--tb=line',
                         SDK+'tests/test_client.py',*tests,strict=False)
            output = result.stdout.decode(errors='replace')
            assert result.returncode in (0,1) and re.search(r'\d+ passed',output)
            failures = re.findall(r'FAILED .*::(test_[a-z_]+)',output)
            assert bool(failures)==bool(result.returncode)
            cases[signature]=(role,failures)
            print(json.dumps(dict(t=time.time_ns()//1_000_000,phase="shadow",version=job.stem,
                                  candidate=role,failed=failures,stats=output.splitlines()[-1][:95])),flush=True)
    count = len(cases)
    failed=sum(len(f) for r,f in cases.values())
    status='failed' if failed else 'passed'
    boundary_names = {
        'test_case_sensitive':'区分大小写',
        'test_space_sensitive':'保留首尾空格',
        'test_normalized':'同时忽略大小写和空格',
    }
    reasons = sorted({boundary_names.get(x, x) for _,rows in cases.values() for x in rows})
    summary=f'{count} 种实现分别打包并运行全部参与任务的测试。'
    if failed:
        summary+=f'共 {failed} 项失败，涉及'+ '、'.join(reasons)+'。'
    else:
        summary+='参与任务的用例均通过。'
    return dict(version=job.stem,status=status,summary=summary,elapsed_ms=round(1000*(time.monotonic()-start)))


async def consume(sessions,python):
    done=set()
    while True:
        if QUEUE.is_dir():
            for job in sorted(QUEUE.glob("*.job")):
                dst=job.with_suffix(".result")
                if job in done or dst.is_file() or job.is_symlink():
                    continue
                try:
                    response=await asyncio.to_thread(produce,job,list(sessions.values()),python)
                    done.add(job)
                    if response:
                        tmp=dst.with_suffix(".pending")
                        tmp.write_text(json.dumps(response,ensure_ascii=False))
                        tmp.replace(dst)
                except Exception as exc:
                    done.add(job)
                    print('shadow-check',job.name,type(exc).__name__,str(exc)[:100],flush=True)
        await asyncio.sleep(1)
