"""Read published OpenCode timing fields. No prompts, reasoning or tool arguments are exported."""
from collections import Counter
import json
import re
import sqlite3
import sys
import uuid

db = sqlite3.connect("file:/opt/traceforge-deploy/opencode-state/opencode/opencode.db?mode=ro",uri=True)
for pair in sys.argv[1:]:
    task,sid=pair.split('=')
    assert str(uuid.UUID(task))==task and re.fullmatch('ses_[A-Za-z0-9]+',sid)
    events=list(db.execute("select type,time_created,time_updated,data from session_message where session_id=? order by seq",(sid,)))
    start=[i for i,v in enumerate(events) if v[0]=='user']
    for idx,i in enumerate(start):
        end=start[idx+1] if idx+1<len(start) else len(events)
        at=events[i][1]
        idle=next((m[1] for m in events[i:end] if m[0]=='idle'),None)
        rows=[json.loads(e[3]) for e in events[i:end] if e[0]=='assistant']
        usage = Counter()
        for m in rows:
            tok=m.get("tokens") or {}
            for k in ['input','output','reasoning']:
                usage[k]+=tok.get(k) or 0
            for k in ['read','write']:
                usage['cache_'+k]+=(tok.get('cache') or {}).get(k) or 0
        tok=next((m['time']['firstToken'] for m in rows if m.get('time',{}).get('firstToken')),None)
        rec=dict(trace_id=task,turn=idx+1,session=sid[:14],provider=at,model=(rows[0].get('model') or {}).get('id') if rows else None,
                 first_token=tok,idle=idle,**usage)
        spans,counts={},Counter()
        for t,stamp,data in db.execute("select type,time_created,data from session_part where session_id=? and time_created>=? and time_created<=? and type in ('tool','text') order by time_created",(sid,at,idle or events[end-1][2])):
            part=json.loads(data)
            if t=='text':
                spans.setdefault('text',stamp)
                continue
            state=part.get('state') or {}
            if state.get('status')!='completed':
                counts['errors']+=1
                continue
            name=part.get('name','')
            counts[name]+=1
            ran=(part.get('time') or {}).get('ran') or stamp
            done=(part.get('time') or {}).get('completed')
            spans.setdefault('tool',ran)
            cmd=str((state.get('input') or {}).get('command','')) if name=='shell' else ''
            if name=='read':
                spans.setdefault('explicit_read',ran)
            if name=='read' or re.search(r'\b(cat|head|tail|less|sed|grep|rg|read_text|read_bytes)\b',cmd):
                spans.setdefault('read',ran)
            if name in ('edit','write','apply_patch') or re.search(r'\b(write_text|write_bytes)\b|\bcat\s*>|\bsed\s+-i',cmd):
                spans.setdefault('write',ran)
                if name=='shell':
                    counts['script']+=1
            if re.search(r'\bgit\s+status\b',cmd) and done:
                spans.setdefault('git_ms',done-ran)
        for k in ['tool','read','explicit_read','write','text','git_ms']:
            rec[k]=spans.get(k)
        for k in ('shell','edit','read','write','script','errors'):
            rec['n_'+k]=counts[k]
        print(json.dumps(rec))
