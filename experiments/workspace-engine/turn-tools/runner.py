"""Test-host-only OpenCode v2 transport double. No Tolfane imports or data access."""
import asyncio, base64, hmac, json, os, signal, tempfile, time, uuid
from pathlib import Path

import uvicorn
from fastapi import FastAPI, Request, HTTPException
from fastapi.responses import JSONResponse, StreamingResponse
import sdk_workload
import shadow_worker
from contextlib import asynccontextmanager

@asynccontextmanager
async def lifecycle(app):
    worker=asyncio.create_task(shadow_worker.consume(sessions,python))
    try:
        yield
    finally:
        worker.cancel()
        await asyncio.gather(worker,return_exceptions=True)


app = FastAPI(lifespan=lifecycle,openapi_url=None, docs_url=None, redoc_url=None)
sessions, active, clients = {}, {}, set()
root = Path('/data/traceforge/joint-work')
home = Path(__file__).parent.resolve()
state = home / 'state'
password = os.environ.pop('OPENCODE_PASSWORD')
assert len(password) > 8
model = dict(providerID='fixture', id='sdk', name='确定性工具执行器', enabled=True)
python = '/opt/traceforge-deploy/agent-venv/bin/python'


def now():
    return time.time_ns() // 1_000_000


def record(phase, **kw):
    print(json.dumps(dict(t=now(), phase=phase, **kw), ensure_ascii=False), flush=True)


def emit(sid, kind, **data):
    evt = dict(type='session.'+kind, data=dict(sessionID=sid, **data))
    for q in clients:
        q.put_nowait(evt)


@app.middleware('http')
async def authenticate(req: Request, call_next):
    want = 'Basic '+base64.b64encode(('opencode:'+password).encode()).decode()
    if not hmac.compare_digest(req.headers.get('Authorization',''),want):
        return JSONResponse({},401)
    return await call_next(req)


async def events():
    q = asyncio.Queue()
    clients.add(q)
    try:
        yield 'data: {"type":"server.connected"}\n\n'
        while True:
            try:
                evt = await asyncio.wait_for(q.get(),6)
                yield 'data: '+json.dumps(evt)+'\n\n'
            except asyncio.TimeoutError:
                yield ': ping\n\n'
    finally:
        clients.discard(q)


def save(s):
    file = state / (s['id']+'.json')
    tmp = file.with_suffix('.next')
    tmp.write_text(json.dumps(s))
    tmp.replace(file)


async def run(s, msg):
    sid = s['id']
    directory = Path(s['location']['directory'])
    task = directory.name
    repo = directory/'deepseek-harness-1226'
    mid = 'msg_'+uuid.uuid4().hex
    parts = []
    entry = dict(type='assistant',id=mid,content=parts,time={'created':now()})
    s['messages'].append(entry)
    await asyncio.sleep(0.18)
    emit(sid,'inbox.delivered',inboxID=msg['id'])
    record('delivered',task=task,prompt=msg['id'],sid=sid)
    outcome = 'succeeded'

    def text(message):
        record("text",task=task,sid=sid)
        uid = uuid.uuid4().hex
        parts.append(dict(id=uid,type='text',text=message))
        emit(sid,'text.ended',assistantMessageID=mid,textID=uid,text=message)

    async def tool(name, args, run_tool):
        uid = 'call_'+uuid.uuid4().hex
        timing = dict(ran=now())
        tool_state = dict(status='running',input=args)
        parts.append(dict(type='tool',tool=name,id=uid,callID=uid,time=timing,state=tool_state))
        emit(sid,'tool.called',callID=uid,tool=name,input=args,assistantMessageID=mid)
        record('start',task=task,tool=name,op=str(args)[:135])
        try:
            value = str(await run_tool())
            output = value[-1800:]
            tool_state.update(status='completed',result=output)
            emit(sid,'tool.success',callID=uid,tool=name,content=[dict(type='text',text=output)])
            return value
        except BaseException as exc:
            tool_state.update(status='error',error=str(exc)[-1300:])
            emit(sid,'tool.failed',callID=uid,tool=name,error=str(exc)[-1300:])
            raise
        finally:
            timing['completed']=now()
            record('end',task=task,tool=name,ms=now()-timing['ran'],result=tool_state.get('result','')[-320:])
            save(s)

    async def command(*argv):
        with tempfile.TemporaryDirectory() as tmp:
            env=dict(PATH='/opt/traceforge-deploy/git/bin:/usr/bin:/bin',HOME=tmp,
                     PYTHONPATH=str(repo/'python/sdk/src')+':'+str(home/'deps'),
                     PYTHONDONTWRITEBYTECODE='1',PYTEST_DISABLE_PLUGIN_AUTOLOAD='1',
                     PYTHONPYCACHEPREFIX=tmp+'/cache',LANG='C.UTF-8')
            proc=await asyncio.create_subprocess_exec(*[x.replace('$TMP',tmp) for x in argv],
                cwd=repo,env=env,start_new_session=True,stdout=-1,stderr=-2)
            try:
                raw,_=await asyncio.wait_for(proc.communicate(),90)
            except BaseException:
                if proc.returncode is None:
                    os.killpg(proc.pid,signal.SIGKILL)
                await proc.wait()
                raise
            output=raw.decode(errors='replace')
            if proc.returncode:
                raise RuntimeError(output[-1200:])
            return output

    try:
        assert directory.parent==root and repo.resolve()==repo and str(uuid.UUID(task))==task
        assert (repo/'.git').is_dir(), 'No authorized checkout at prompt admission'
        if '本轮候选工作目录：' in msg['text']:
            assert s.get('case') in {'L4', 'L5'}, 'adaptation lost its original session'
            stage=Path(msg['text'].split('本轮候选工作目录：',1)[1].splitlines()[0])
            expected=Path('/data/traceforge/snapshots/repository-updates')/task
            assert stage.parent.parent==expected and stage.resolve()==stage
            assert stage.name.startswith('a-') and len(stage.name)==34
            repo=stage/'deepseek-harness-1226'
            assert repo.resolve()==repo and (repo/'.git').is_file()
            record('adapt',task=task,sid=sid)
        async def shell(*argv):
            return await tool('Bash',dict(command=' '.join(argv)),lambda:command(*argv))
        await sdk_workload.execute(s,msg['text'],repo,tool,shell,text,python)
    except asyncio.CancelledError:
        outcome='interrupted'
        text('执行已停止')
    except Exception as exc:
        outcome='failed'
        text('工具验证失败 '+(str(exc) or type(exc).__name__)[-900:])
        record('failure',task=task,reason=repr(exc)[-1300:])
    finally:
        entry['time']['completed']=now()
        s['messages'].append(dict(type='idle',id=uuid.uuid4().hex,outcome=outcome))
        save(s)
        active.pop(sid,None)
        emit(sid,'execution.'+outcome)
        record(outcome,task=task,sid=sid)


@app.api_route('/api/{path:path}',methods=['GET','POST','PATCH','DELETE'])
async def handle(path:str,req:Request):
    data = await req.json() if await req.body() else {}
    if path=='info':return {'version':'2.4.2-test'}
    if path=='event':return StreamingResponse(events(),media_type='text/event-stream')
    if path=='config':return [{'info':{'model':'fixture/sdk'}}]
    if path=='agent':return {'data':[dict(id='build',model=model)]}
    if path in ('integration','model'):return {'data':[model] if path=='model' else []}
    if path=='session/active':return {'data':{k:{} for k in active}}
    if path=='session':
        sid='ses_'+uuid.uuid4().hex
        s=dict(id=sid,time=dict(created=now()),messages=[],permissions=data.get('permissions',[]),
               location=data['location'],model=model)
        sessions[sid]=s
        save(s)
        return {'data':s}
    _,_,rest=path.partition('/')
    sid,_,op=rest.partition('/')
    if sid not in sessions:return JSONResponse({'_tag':'SessionNotFoundError'},404)
    s=sessions[sid]
    if not op:
        if req.method=='PATCH':s['permissions']=data.get('permissions',[])
        return {'data':{k:v for k,v in s.items() if k!='messages'}}
    if op=='message':return {'data':s['messages'],'cursor':{}}
    if op in ('inbox','form','permission','model','agent'):return {'data':[]}
    if req.method == 'DELETE' and op.startswith('inbox/'):
        # Prompts enter the running queue immediately. Deleting a delivered
        # inbox item must leave the active job for the explicit interrupt.
        return {'data': True}
    if op=='prompt':
        if sid in active: raise HTTPException(409)
        record('received',task=Path(s['location']['directory']).name,prompt=data['id'],sid=sid)
        if '限流中断。' in data['text']:
            return JSONResponse({"error":{"code":"provider.free-limit","message":"429 provider.free-limit"}},429)
        msg=dict(id=data['id'],type='user',text=data['text'])
        if not any(m['id']==msg['id'] for m in s['messages']):
            s['messages'].append(msg)
            save(s)
            active[sid]=asyncio.create_task(run(s,msg))
        return {'data':dict(id=msg['id'])}
    if op=='interrupt':
        if sid in active:
            job=active[sid]
            job.cancel()
            await asyncio.gather(job,return_exceptions=True)
        return {'data':{'interrupted':True},'interrupted':True}
    raise HTTPException(404)


if __name__=='__main__':
    for f in state.glob('ses_*.json'):
        session=json.loads(f.read_text())
        sessions[session['id']]=session
    uvicorn.run(app,host='172.18.0.1',port=4097,access_log=False)
