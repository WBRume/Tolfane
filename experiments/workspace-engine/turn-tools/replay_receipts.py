"""Verify independent IDE patches, all permutations, wheel and SDK contracts on QA."""
import hashlib
import itertools
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent
ROLES = tuple(sys.argv[1:]) or ("F1", "F2", "F3")
TESTS = {"R1-A":"session_subscription_parent_chain","R1-B":"session_subscription_receipt_diagnostics",
         "R1-S":"jsonrpc_request_id_validation"}
advanced = tuple(k+"-advanced" for k in ("R1-A","R1-B"))
assert ROLES in (("F1", "F2", "F3"), tuple(TESTS), advanced, ("R2-T", "R3-U"))
TESTS.update({"R2-T":"budget_policy","R3-U":"reconnect_policy"})
TESTS.update({k:TESTS[k.removesuffix("-advanced")] for k in advanced})
GIT_DIR = "/data/traceforge/repos/deepseek-harness.git"
receipts = {role: json.loads((ROOT / (role + '.json')).read_bytes()) for role in ROLES}
base, = {r['base'] for r in receipts.values()}
trees = set()
for role in ROLES:
    assert hashlib.sha256((ROOT / (role + '.patch')).read_bytes()).hexdigest() == receipts[role]['sha256']
for order in [*( (r,) for r in ROLES), *itertools.permutations(ROLES)]:
    with tempfile.TemporaryDirectory(dir="/data/traceforge", prefix="receipt-") as temp:
        env = dict(GIT_DIR=GIT_DIR, GIT_WORK_TREE=temp, GIT_INDEX_FILE=temp + "/index",
                   PATH="/opt/traceforge-deploy/git/bin:/usr/bin:/bin", LANG="C.UTF-8",
                   HOME=temp, TMPDIR=temp, PYTHONDONTWRITEBYTECODE="1",
                   PYTHONPATH=temp + '/python/sdk/src:' + str(ROOT / 'deps'),
                   PYTEST_DISABLE_PLUGIN_AUTOLOAD='1')

        def run(*cmd, cwd=temp):
            return subprocess.check_output(cmd, cwd=cwd, env=env, timeout=65, text=True).strip()

        run('git', 'read-tree', base)
        for role in order:
            run('git', 'apply', '--cached', '--whitespace=error-all', str(ROOT / (role + '.patch')))
        tree = run('git', 'write-tree')
        if len(order) == 1:
            assert tree == receipts[role]['tree']
            if order[0] in advanced:
                run("git","read-tree",base)
                run("git","apply","--cached","--whitespace=error-all",str(ROOT/(role.removesuffix("-advanced")+'.patch')))
                assert run('git', 'write-tree') == tree
        else:
            trees.add(tree)
            assert len(trees) == 1
            if order[0] in advanced:
                reference = [json.loads(l)["tree"] for l in (ROOT/'real-replay.jsonl').read_text().splitlines() if '+' in json.loads(l)["order"]]
                assert len(reference)==6 and set(reference)=={tree}
        event = dict(order='+'.join(order), base=base, tree=tree, t=time.time_ns()//1_000_000)
        # Each identical tree only needs to be built once.
        if len(order) == 1 or order == ROLES:
            paths = run("git","ls-files","-z","--","python/sdk").strip("\0").split("\0")
            assert all(p.startswith('python/sdk/') and '..' not in Path(p).parts for p in paths)
            subprocess.run(['git','checkout-index','--prefix='+temp+'/','-z','--stdin'],
                           input='\0'.join(paths)+'\0', text=True, cwd=temp, env=env, timeout=45, check=True)
            sdk = Path(temp)/'python/sdk'
            run(sys.executable, '-m', 'hatchling','build','-t','wheel','-d',temp+'/dist',cwd=sdk)
            result = run(sys.executable, '-m', 'pytest', '-p', 'no:cacheprovider', '-o','addopts=',
                         '-q','--tb=short','tests/test_client.py',
                         *(['tests/test_jsonrpc_request_id_validation.py'] if order[0] in advanced else []),
                         *['tests/test_'+TESTS.get(r,r.lower()+'_contract')+'.py' for r in order],cwd=sdk)
            event.update(wheel=True, tests=result.splitlines()[-1])
        print(json.dumps(event), flush=True)
