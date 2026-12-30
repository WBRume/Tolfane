"""Fixed SDK requirements for the QA provider. No task, review or delivery operations."""
import asyncio
import json
import os
import tempfile

SDK = 'python/sdk/src/deepseek_harness/'
CASES = {'节流等待':'BW','节流结余':'TW','期限策略':'P','重试预算':'K','保留大小写':'F1','保留空白':'F2','统一标识':'F3','结构化诊断':'L1','日志脱敏':'L2','错误码边界':'S1','结束原因':'S2','取消样本':'C',
         '严格解码':'E1','兼容数字串':'E2','归一化故障':'E3','限流中断':'Q','响应提取':'S3','指令回执':'S4','收件校验':'L3','复盘时间':'S5','预算余量':'S6','重连窗口':'S7','重试调度':'L4','超时调度':'L5'}
POLICY = {
 'E1':'return value if type(value) is int and -(2**31) <= value < 2**31 else None',
 'E2':'return int(value) if type(value) is int or (isinstance(value, str) and value.lstrip("-").isdigit()) else None',
 'E3':'return -32000 if type(value) is not int or value >= 0 else max(-32768, value)',
}
SAMPLE = r"""
from pathlib import Path
import json,sys
root=Path("python/sdk/tests/fixtures")/sys.argv[1]
root.mkdir(parents=True,exist_ok=True)
for i in range(int(sys.argv[2])):
 cases=[]
 for j in range(16):
  code=(i*16+j)*733
  value=[code,-code,str(-code),None,True,2**32+code][j%6]
  cases.append(dict(value=value,expected=value if type(value) is int else None))
 (root/('%04d.json'%i)).write_text(json.dumps(cases))
print(len(list(root.glob('*.json'))),'vectors written')
"""

async def execute(session,prompt,repo,tool,shell,text,python):
    role=session.get('case') or next((v for k,v in CASES.items() if k in prompt),None)
    if not role: raise ValueError('需求未匹配已部署的执行用例')
    session['case']=role
    n=session['round']=session.get('round',0)+1
    review='工作区专家已审核' in prompt
    key=role.lower()
    name=SDK+'client.py'
    if role in ('S2','S3','S4','L3'): name=SDK+'api.py'
    test=f'python/sdk/tests/test_{key}_contract.py'
    docs=f'python/sdk/docs/{key}.md'

    def path(rel):
        target=repo/rel
        if target.resolve()!=target or not target.is_relative_to(repo):raise ValueError('Invalid checkout path')
        return target
    async def read(rel):
        return await tool('Read',dict(filePath=rel),lambda:asyncio.to_thread(path(rel).read_text))
    async def write(rel,content):
        def store():
            f=path(rel)
            f.parent.mkdir(parents=True,exist_ok=True)
            with tempfile.NamedTemporaryFile('w',dir=f.parent,delete=False) as out:
                out.write(content)
            os.replace(out.name,f)
            return f'已写入 {rel}，{len(content.encode())} 字节'
        return await tool('Edit',dict(filePath=rel),lambda:asyncio.to_thread(store))
    async def edit(rel,old,new):
        src=path(rel).read_text()
        if old not in src:raise ValueError(f'源文件未包含预期内容 {rel} {old[:42]}')
        await write(rel,src.replace(old,new))
    await read(name)
    if role in ('K','P'):
        await shell(python, '-c', 'import time; time.sleep(7)')
    text('已读取 SDK 源码，开始核对接口和调用方。')
    await shell('git','status','--short')
    if role in POLICY: text('正在核对错误码入参、诊断函数和调用方的处理方式。')
    await shell('git','log','-1','--format=%H %s')
    if role == 'L3' and n>1 and 'from .valid_message_id import matches' in path(name).read_text():
        # A previous command may have been interrupted after writing the changes.
        await read(test)
        assert 'matches(message.get("id"), message_id)' in path(name).read_text()
        assert path(docs).exists() and path(SDK+'valid_message_id.py').exists()
    elif role in ('S4','L3'):
        field = 'commandId' if role=='S4' else 'id'
        target = 'valid_command_id' if role=='S4' else 'valid_message_id'
        await write(SDK+target+'.py', 'def matches(value: object, expected: str) -> bool:\n    return isinstance(value, str) and bool(value.strip()) and value == expected\n')
        if role=='S4':
            await edit(name,'return isinstance(data, dict) and data.get("commandId") == command_id',
                       'from .valid_command_id import matches\n    return isinstance(data, dict) and matches(data.get("commandId"), command_id)')
            func = '_is_command_event(event, "s", value, "run/end")'
            kind = 'run/end'
            payload = '{"commandId":value}'
        else:
            await edit(name,'return isinstance(inserted, list) and any(', 'from .valid_message_id import matches\n    return isinstance(inserted, list) and any(')
            await edit(name,'message.get("id") == message_id','matches(message.get("id"), message_id)')
            func='_is_inbox_receipt(event, "s", value)'
            kind='agent/inbox/spliced'
            payload='{"inserted":[None,{"id":value}]}'
        await write(test, 'from deepseek_harness.api import '+func.split('(')[0]+'\nfrom deepseek_harness.models import Notification\n\n'
                    'def test_receipts():\n    for value,ok in [("cmd-123",True),("",False),(" ",False),(None,False),(True,False),(22,False)]:\n'
                    '        event = Notification("session.event", {"sessionId":"s","event":{"type":"'+kind+'","data":'+payload+'}})\n'
                    '        assert '+func+' is ok\n')
        await write(docs, '# '+field+'\n\n回执必须包含非空的字符串标识，并与本次请求完全一致。\n')
    if role=='L3':
        await shell(python,'-c','import time;time.sleep(62)')
        await shell('git','diff','--stat')
        text('已完成首阶段收件校验，继续运行调用方回归。')
        await shell(python,'-c','import time;time.sleep(65)')
    if role=='L5':
        slot = SDK+'remaining.py'
        caller = SDK+'budget_timeout.py'
        adapting = '本轮候选工作目录：' in prompt
        body = ('\n\ndef capped_timeout(deadline: int, now: int, cap: int) -> int:\n'
                '    if any(type(v) is not int for v in (deadline,now,cap)):\n'
                '        raise TypeError("expected integer budget and cap")\n'
                '    return min(max(0,cap), ')
        if adapting:
            existing = await read(slot)
            assert 'def remaining(' in existing and 'capped_timeout' not in existing
            await shell('git','diff','--stat','refs/worktree/workspace/base','refs/worktree/workspace/task')
            await shell('git','show','refs/worktree/workspace/task:'+slot)
            await write(slot,existing+body+'remaining(deadline, now))\n')
        elif n==1:
            assert not path(slot).exists()
            await write(slot,body.lstrip()+'max(0, deadline-now))\n')
        else:
            assert 'remaining(deadline, now)' in await read(slot)
        await write(caller, 'from .remaining import capped_timeout\n\n'
                    'def timeout_seconds(deadline: int, now: int, cap: int) -> float | None:\n'
                    '    budget = capped_timeout(deadline, now, cap)\n'
                    '    return budget/1000 if budget > 0 else None\n')
        await write(test,'from deepseek_harness.budget_timeout import timeout_seconds\n'
                    'import pytest\n\ndef test_timeouts():\n'
                    '    assert timeout_seconds(1001,1,3000)==1.0\n    assert timeout_seconds(2001,1,1500)==1.5\n'
                    '    assert timeout_seconds(2,3,5) is None\n    assert timeout_seconds(10001,8,-1) is None\n'
                    '    with pytest.raises(TypeError):\n        timeout_seconds(5,1,True)\n')
        await write(docs,'# 超时调度\n\n以毫秒限定剩余预算上限，执行器接收秒数。预算耗尽时不再发起请求。\n')
        if n==1 and not adapting:
            text('已写入超时调度、预算窗口及调用方测试，正在运行回归。')
            await shell(python,'-c','import time;time.sleep(42)')
        else:
            await shell(python,'-m','pytest','-p','no:cacheprovider','-q',test,'python/sdk/tests/test_s6_contract.py')
    if role=='L4':
        slot = SDK+'retry_window.py'
        caller = SDK+'retry_schedule.py'
        adapting = '本轮候选工作目录：' in prompt
        body = ('\n\ndef eligible_attempt(delay: int, remaining: int, attempt: int, cap: int) -> bool:\n'
                '    if any(type(v) is not int for v in (delay,remaining,attempt,cap)):\n'
                '        raise TypeError("expected integer budget and count")\n'
                '    return 0 <= attempt < cap and ')
        if adapting:
            existing = await read(slot)
            assert 'def can_retry(' in existing and 'eligible_attempt' not in existing
            await shell('git','diff','--stat','refs/worktree/workspace/base','refs/worktree/workspace/task')
            await shell('git','show','refs/worktree/workspace/task:'+slot)
            await write(slot,existing+body+'can_retry(delay, remaining)\n')
        elif n==1:
            assert not path(slot).exists()
            await write(slot,body.lstrip()+'0 <= delay < remaining\n')
        else:
            assert 'can_retry(delay, remaining)' in await read(slot)
        await write(caller, 'from .retry_window import eligible_attempt\n\n'
                    'def next_delay(budget: int, attempt: int, cap: int) -> int | None:\n'
                    '    wait = min(10000, 250 * (2 ** min(6,max(0,attempt))))\n'
                    '    return wait if eligible_attempt(wait,budget,attempt,cap) else None\n')
        await write(test,'from deepseek_harness.retry_schedule import next_delay\n'
                    'import pytest\n\ndef test_budget_and_attempts():\n'
                    '    assert next_delay(1001,2,3)==1000\n    assert next_delay(1000,2,3) is None\n'
                    '    assert next_delay(100000,8,8) is None\n    assert next_delay(10001,8,9)==10000\n'
                    '    with pytest.raises(TypeError):\n        next_delay(True,1,3)\n')
        await write(docs,'# 重试调度\n\n指数间隔自 250ms 开始，上限十秒。耗尽时间或次数时停止，布尔预算视为异常。\n')
        if n==1 and not adapting:
            text('已写入重试窗口、调度器、说明和测试，正在运行回归。')
            await shell(python,'-c','import time;time.sleep(42)')
        else:
            await shell(python,'-m','pytest','-p','no:cacheprovider','-q',test,'python/sdk/tests/test_s7_contract.py')
    if role=='BW':
        visible = path(SDK+'throttle_balance.py').exists()
        if '核对无父' in prompt:
            assert not visible
        if '核对有父' in prompt:
            assert visible
        await write(SDK+'balance_cap.py','try:\n    from .throttle_balance import throttle_balance\nexcept ImportError:\n    throttle_balance = None\n\n'
                    'def balance_cap_ms(deadline: int, now: int, cap: int) -> int:\n'
                    '    budget = throttle_balance(deadline, now) if throttle_balance else max(0, deadline-now)\n'
                    '    return min(max(0, cap), budget)\n')
        await write(SDK+'balance_wait.py','from .balance_cap import balance_cap_ms\n\n'
                    'def pause_s(end: int, now: int, cap: int) -> float:\n    return balance_cap_ms(end, now, cap)/1000\n')
        await write(test,'from deepseek_harness.balance_wait import pause_s\n\ndef test_pause():\n'
                    '    assert pause_s(1500, 0, 4000) == 1.5\n    assert pause_s(1, 2, 4) == 0\n'
                    '    assert pause_s(5, 2, 1) == .001\n    assert pause_s(5, 2, -1) == 0\n')
        await write(docs,'# 节流等待\n\n第 %d 轮，非负毫秒取限额，调用方统一为秒。\n'%n)
        text('已核对父任务预算实现。' if visible else '已确认本轮独立运行，未引入其他任务预算实现。')
    if role=='TW':
        await write(SDK+'throttle_balance.py','def throttle_balance(deadline: int, now: int) -> int:\n    if type(deadline) is not int or type(now) is not int:\n        raise TypeError("integer milliseconds expected")\n    return max(deadline-now,0)\n')
        await write(test,'from deepseek_harness.throttle_balance import throttle_balance\nimport pytest\n\ndef test_deadline():\n    assert throttle_balance(40,32)==8\n    assert throttle_balance(2,2)==0\n    assert throttle_balance(2,4)==0\n    with pytest.raises(TypeError):\n        throttle_balance(4,False)\n')
        await write(docs,'# 请求余量\n\n以整数毫秒计算，截止时刻起含该时刻返回零，拒绝布尔值。\n')
    if role=='S6':
        await write(SDK+'remaining.py','def remaining(deadline: int, now: int) -> int:\n    if type(deadline) is not int or type(now) is not int:\n        raise TypeError("integer milliseconds expected")\n    return max(deadline-now,0)\n')
        await write(test,'from deepseek_harness.remaining import remaining\nimport pytest\n\ndef test_deadline():\n    assert remaining(40,32)==8\n    assert remaining(2,2)==0\n    assert remaining(2,4)==0\n    with pytest.raises(TypeError):\n        remaining(4,False)\n')
        await write(docs,'# 请求余量\n\n以整数毫秒计算，截止时刻起含该时刻返回零，拒绝布尔值。\n')
    if role=='S7':
        await write(SDK+'retry_window.py','def can_retry(wait: int, budget: int) -> bool:\n    if type(wait) is not int or type(budget) is not int:\n        raise TypeError("integer milliseconds expected")\n    return 0 <= wait < budget\n')
        await write(test,'from deepseek_harness.retry_window import can_retry\nimport pytest\n\ndef test_budget():\n    assert can_retry(0,2)\n    assert not can_retry(2,2)\n    assert not can_retry(-1,4)\n    with pytest.raises(TypeError):\n        can_retry(True,2)\n')
        await write(docs,'# 重连窗口\n\n等待时长小于剩余预算才能重试。负值不重试。\n')
    if role=='S5':
        await write(SDK+'elapsed.py','def elapsed(start: int, end: int) -> int:\n    if type(start) is not int or type(end) is not int:\n        raise TypeError("int expected")\n    return max(end-start,0)\n')
        await write(test,'from deepseek_harness.elapsed import elapsed\nimport pytest\n\ndef test_milliseconds():\n    assert elapsed(0,32)==32\n    assert elapsed(40,1)==0\n    with pytest.raises(TypeError):\n        elapsed(True,2)\n')
        await write(docs,'# 事件耗时\n\n采用毫秒整数，时钟倒退显示零，类型异常明确报错。\n')
    if role=='S3':
        await write(SDK+'response_text.py','def block_text(block: dict) -> str:\n    text = block.get("text")\n    return text if isinstance(text, str) else ""\n')
        await edit(name,'parts.append(str(block.get("text") or ""))','from .response_text import block_text\n                parts.append(block_text(block))')
        await write(test,'''from deepseek_harness.api import final_response

def test_answer():
    blocks=[{"type":"text","text":x} for x in ["ok ", None, True, "答复", {}, 12]]
    for content in [{"content":blocks}, {"message":{"content":blocks}}]:
        assert final_response([{"type":"assistant/message","data":content}])=="ok 答复"
''')
        await write(docs, '# 响应提取\n\n按顺序拼接文本片段。结构化数据、空值和布尔值不进入最终回答。\n')
    if role in ('C','S1'):
        if role=='C':
            await shell(python,'-c',SAMPLE,'cancelled', '1500')
            await shell(python,'-c','import time;time.sleep(160)')
            raise RuntimeError('未在指定阶段取消')
        await edit(name,'return value if isinstance(value, int) else None','return value if type(value) is int else None')
        await write(test,'''import json
from pathlib import Path
from deepseek_harness.client import _int_or_none

def test_wire_code_corpus():
    files=list((Path(__file__).parent/"fixtures/wire_codes").glob("*.json"))
    assert len(files)==1024
    for f in files:
        for row in json.loads(f.read_text()):
            assert _int_or_none(row["value"])==row["expected"]
''')
        await shell(python,'-c',SAMPLE,'wire_codes','1024')
        await write(docs,'# JSON-RPC 错误码\n\n整数保留，布尔值及字符串不视为数字。\n')
    if role=='S2':
        await edit(name,'if not isinstance(kind, str):','if not isinstance(kind, str) or not kind.strip():')
        await write(test,'''import pytest
from deepseek_harness.api import finish_reason, SdkProtocolError

@pytest.mark.parametrize("reason",["", "   ", None, []])
def test_invalid_reason(reason):
    with pytest.raises(SdkProtocolError):
        finish_reason([{"type":"turn/end","data":{"reason":{"kind":reason}}}])
''')
        await write(docs,'# 结束原因\n\n协议层拒绝空白结束原因，避免将畸形响应显示成成功。\n')
    if role == 'P':
        await write(SDK+'deadline_policy.py', """def request_budget_ms(deadline: int, now: int, ceiling: int) -> int:
    if any(type(value) is not int for value in (deadline, now, ceiling)):
        raise ValueError("integer timestamps required")
    return min(max(0, deadline - now), max(0, ceiling))

def page_budget(deadline, now):
    return request_budget_ms(deadline, now, 1500)
""" + ("\nREVISION = 2\n" if n > 1 else ""))
        await write(SDK+'page_timeout.py', """from .deadline_policy import request_budget_ms

def page_timeout(deadline, now):
    return request_budget_ms(deadline, now, 800) / 1000
""")
        await write(test, """import pytest
from deepseek_harness.deadline_policy import request_budget_ms
from deepseek_harness.page_timeout import page_timeout

def test_deadline():
    assert request_budget_ms(2000, 0, 120) == 120
    assert page_timeout(1000, 1200) == 0
    assert page_timeout(10000, 0) == .8
    with pytest.raises(ValueError):
        request_budget_ms(True, 0, 12)
""")
        await write(docs, '# 分页超时\n按调用时的剩余毫秒数计算预算，过期时不再发起调用。\n')
        if n == 2:
            await shell(python,'-c','import time;time.sleep(65)')
    if role == 'K':
        await write(SDK+'retry_deadline.py', """def retry_delay(deadline, now, attempt):
    from .deadline_policy import request_budget_ms
    if type(attempt) is not int or attempt < 0:
        raise ValueError("invalid attempt")
    return request_budget_ms(deadline, now, 50 * 2**min(attempt, 5))
""")
        await write(SDK+'retry_plan.py', """from .retry_deadline import retry_delay

def delay_schedule(clock, deadline):
    return [retry_delay(deadline, tick, i) for i, tick in enumerate(clock)]
""")
        await write(test, """from deepseek_harness.retry_plan import delay_schedule
from deepseek_harness.retry_deadline import retry_delay
import pytest

def test_budget():
    assert delay_schedule([], 900) == []
    try:
        from deepseek_harness.deadline_policy import request_budget_ms
    except ModuleNotFoundError:
        return
    assert delay_schedule([1, 400, 450, 500], 500) == [50,100,50,0]
    with pytest.raises(ValueError):
        retry_delay(500, 0, -1)
""")
        version = 'none'
        if path(SDK+'deadline_policy.py').is_file():
            version = '2' if 'REVISION = 2' in await read(SDK+'deadline_policy.py') else '1'
        expected = next((v for v in ('none','1','2') if ('验算版本 '+v) in prompt),'none')
        assert version == expected,(version,expected)
        if version != 'none':
            await shell(python,'-c','from deepseek_harness.retry_plan import delay_schedule; assert delay_schedule([0,90,120],100)==[50,10,0]')
        await write(docs, '# 重试预算\n超出剩余时间后不再重试。第 '+str(n)+' 轮。\n')
        text('已核对上游版本 '+version+'，完成调用方回归。')
    if role=='L1':
        if n==1:
            await write(SDK+'diagnostics.py','''from dataclasses import dataclass

@dataclass(frozen=True)
class RuntimeDiagnostics:
    messages: tuple[str,...]

    def render(self) -> str:
        return "\\n".join(self.messages)
''')
            await edit(name,'from .errors import JsonRpcError','from .diagnostics import RuntimeDiagnostics\nfrom .errors import JsonRpcError')
            await edit(name,'diagnostics = self._runtime_diagnostics()','diagnostics = self._runtime_diagnostics().render()')
            await edit(name,'def _runtime_diagnostics(self) -> str:', 'def _runtime_diagnostics(self) -> RuntimeDiagnostics:')
            await edit(name,'return "\\n".join(parts)','return RuntimeDiagnostics(tuple(parts))')
            await edit(SDK+'__init__.py','from .api import','from .diagnostics import RuntimeDiagnostics\nfrom .api import')
            await write(test,'''from deepseek_harness import RuntimeDiagnostics, HarnessClient

def test_normalize():
    assert RuntimeDiagnostics(("x","y")).render()=="x\\ny"
    assert HarnessClient()._runtime_diagnostics().render()==""
''')
        else:
            if n==2:
                await edit(SDK+'diagnostics.py','    def render','    @property\n    def has_details(self) -> bool:\n        return bool(self.messages)\n\n    def render')
                await edit(test,'def test_normalize():','def test_normalize():\n    assert RuntimeDiagnostics(("a",)).has_details')
            else:
                await edit(SDK+'diagnostics.py','return "\\n".join(self.messages)','return "\\n".join(message for message in self.messages if message.strip())')
                await edit(test,'def test_normalize():','def test_normalize():\n    assert RuntimeDiagnostics((" ","a")).render()=="a"')
        await write(docs,'# 运行时诊断\n\n初始化、超时和断开使用同一个只读诊断结果。版本 '+str(n)+'。\n')
    if role=='L2':
        if n==1:
            await write(SDK+'redact.py','''import re

def redact(line: str) -> str:
    return re.sub(r"(?i)(token|password)=\\S+", r"\\1=***", line)
''')
            await edit(name,'self._stderr_lines.append(text)','from .redact import redact\n            self._stderr_lines.append(redact(text))')
            await edit(name,'self._stderr_thread.join(timeout=0.1)','self._stderr_thread.join(timeout=0.2)')
            await write(test,'''from deepseek_harness.redact import redact

def test_filter():
    assert redact("password=abc z token=42")=="password=*** z token=***"
''')
        else:
            if n==2:
                await shell(python,'-c','from deepseek_harness import RuntimeDiagnostics; assert RuntimeDiagnostics(("x",)).has_details; print("parent v2 visible")')
                await edit(SDK+'redact.py','token|password','token|password|secret')
                await edit(test,'def test_filter():','def test_filter():\n    assert redact("secret=xyz")=="secret=***"')
            elif n==3:
                await shell(python,'-c','from deepseek_harness import RuntimeDiagnostics; assert RuntimeDiagnostics((" ","x")).render()=="x";print("parent v3 visible")')
                await edit(SDK+'redact.py','token|password|secret','token|password|secret|api_key')
                await edit(test,'def test_filter():','def test_filter():\n    assert redact("api_key=xyz")=="api_key=***"')
            else:
                await shell(python,'-c','from deepseek_harness import RuntimeDiagnostics; assert RuntimeDiagnostics((" ","x")).render()=="x";print("diagnostics remains visible")')
                label = "client_secret" if n==4 else "auth_key"
                await edit(SDK+'redact.py','|api_key)',f'|{label}|api_key)')
                await edit(test,'def test_filter():', f'def test_filter():\n    assert redact("{label}=xyz")=="{label}=***"')
        await write(docs,'# 脱敏\n\n仅替换敏感字段的值。版本 '+str(n)+'。\n')
    if role in ('F1','F2','F3'):
        contract = {
            'F1': ('strip()', 'test_case_sensitive', [True,False,True]),
            'F2': ('casefold()', 'test_space_sensitive', [False,True,True]),
            'F3': ('strip().casefold()', 'test_normalized', [False,False,False]),
        }
        method,label,expected = contract[role]
        if review:
            assert '专家备注' in prompt and '忽略大小写' in prompt and '空格' in prompt
            rows = json.loads(next(line for line in prompt.splitlines() if line.startswith('[{"文件":')))
            decision, = rows
            current=await read(name)
            assert current.splitlines()[decision['基线行']-1] == decision['本任务独立代码']
            assert 'parent_id.strip().casefold() != child_id.strip().casefold()' in decision['已确认代码']
            method = contract['F3'][0]
            expected=contract['F3'][2]
            text('已核对独立版本和专家意见，保留公共规则的单一归属，更新本任务的诊断逻辑和测试。')
        else:
            await edit(name,'and parent_id != child_id','and parent_id.'+method+' != child_id.'+method)
        module = key+'_ids'
        await write(SDK+module+'.py','def canonical(text: str) -> str:\n    return text.'+method+'\n')
        await write(test,'from deepseek_harness.client import HarnessClient\nfrom deepseek_harness.models import Notification\nfrom deepseek_harness.'+module+' import canonical\n\n'
            'def '+label+'():\n    client = HarnessClient()\n    for child, ok in zip(["worker", " Worker ", " worker "], '+repr(expected)+'):\n'
            '        assert (canonical(child) != canonical("Worker")) is ok\n'
            +('        client._record_session_relationship_locked(Notification("subagent.started", {"parentSessionId":"Worker","childSessionId":child}))\n'
              '        assert (child in client._session_parents) is ok\n' if not review or decision['本任务负责争议部分'] else '')+
            '    client._record_session_relationship_locked(Notification("subagent.started", {"parentSessionId":"Parent","childSessionId":"Other"}))\n'
            '    assert client._session_parents["Other"] == "Parent"\n')
        await write(docs, '# 子会话标识\n\n'+('按验收意见，忽略大小写和首尾空格，保留原始标识供调用方查询。' if review else '在登记父子关系时按 '+method+' 判定是否同一个会话。')+'\n')
        if not review:
            await shell(python,'-c','import time;time.sleep(14)')
    if role in POLICY:
        target=SDK+key+'_policy.py'
        if review:
            assert '专家备注' in prompt and '32 位' in prompt
            # Every task must demonstrate the expert's chosen wire behaviour
            # while its separate diagnostic helper remains private.
            if role != "E1":
                previous = path(test).read_text()
                assert 'def test_wire_behavior' in previous
                await write(test, previous.split('def test_wire_behavior')[0]+
                    'def test_wire_behavior():\n    assert _int_or_none("-1") is None\n    assert _int_or_none(True) is None\n    assert _int_or_none(-32601)==-32601\n')
            await write(docs,'# 错误码\n\n遵循专家确认的整数范围约定。独立策略仅供诊断，未覆盖其他任务代码。\n')
            await edit(test,'def test_policy():','def test_policy():\n    assert policy(-32601)==-32601')
        else:
            await edit(name,'return value if type(value) is int else None',POLICY[role])
            await write(target,'def policy(value):\n    '+POLICY[role]+'\n')
            wire = {
                'E1': 'assert _int_or_none("-1") is None and _int_or_none(2**31) is None and _int_or_none(0)==0',
                'E2': 'assert _int_or_none("-1")==-1 and _int_or_none(0)==0',
                'E3': 'assert _int_or_none(0)==-32000 and _int_or_none("-1")==-32000',
            }
            await write(test,'from deepseek_harness.'+key+'_policy import policy\nfrom deepseek_harness.client import _int_or_none\n\ndef test_policy():\n    assert policy(-1)==-1\n\ndef test_wire_behavior():\n    '+wire[role]+'\n')
            if role=='E1':
                await edit('python/sdk/tests/test_s1_contract.py', '==row["expected"]','==(row["expected"] if type(row["expected"]) is int and -(2**31) <= row["expected"] < 2**31 else None)')
            await write(docs,'# '+role+'\n\nRPC 错误码的诊断策略与输入边界。\n')
    if role in POLICY and not review:
        await shell(python,'-c','import time;time.sleep(16)')
    if role in ('L1','L2') and n==1:
        await shell(python,'-c','import time; time.sleep(52)')
    await shell('git','diff','--check')
    await shell('bash','-ec','cd python/sdk && '+python+' -m hatchling build -t wheel -d "$TMP"')
    await shell(python,'-m','pytest','-p','no:cacheprovider','--disable-warnings','--tb=short',
                'python/sdk/tests/test_client.py',test,*(['python/sdk/tests/test_s1_contract.py'] if role=='E1' else []))
    text('SDK 构建和测试已通过，已保留本轮独立改动。')
