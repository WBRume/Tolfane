"""Join UI, kernel, provider, task and execution-node timings without provider text."""
import csv
import datetime
import json
import re
import sys
from pathlib import Path

raw, dest = map(Path, sys.argv[1:3])
dest.mkdir(exist_ok=True,parents=True)

def read(name):
    return [json.loads(s) for s in (raw/name).read_text(encoding="utf-8-sig").splitlines() if s.strip()]

def emit(name, rows):
    if not rows: return
    with (dest/name).open("w", newline="", encoding="utf-8-sig") as f:
        w = csv.DictWriter(f, list(dict.fromkeys(k for r in rows for k in r)))
        w.writeheader()
        w.writerows(rows)

def select(rows, **terms):
    return [r for r in rows if all(r.get(k)==v for k,v in terms.items())]

def first(rows, key="t", **terms):
    return next((r[key] for r in rows if all(r.get(k)==v for k,v in terms.items())), None)

def gap(start,end):
    return None if None in (start,end) else end-start

def resource(start,end):
    sub=[s for s in measures if start <= s["t"] <= end]
    cpu=read_mib=write_mib=ram=rss=wait=None
    if len(sub)>1:
        delta=[b-a for a,b in zip(sub[0]["cpu"],sub[-1]["cpu"])]
        cpu=round(100*(1-(delta[3]+delta[4])/max(1,sum(delta))),1)
        wait=round(100*delta[4]/max(1,sum(delta)),1)
        read_mib,write_mib=[round((sub[-1]["disk"][i]-sub[0]["disk"][i])/2048,1) for i in (2,6)]
        ram=int(min(s["available_kib"] for s in sub)/1024)
        agent=[s["traceforge-workspace-agent.service"]["rss_kib"] for s in sub if "traceforge-workspace-agent.service" in s]
        if agent:rss=round(max(agent)/1024,1)
    return dict(host_cpu_pct=cpu,host_iowait_pct=wait,available_min_mib=ram,host_read_mib=read_mib,
                host_write_mib=write_mib,agent_peak_rss_mib=rss,samples=len(sub))

tasks={r["id"]:r for r in read("task.jsonl")}
provider=read("provider.jsonl")
ui=read("timing.jsonl")
for r in ui:r['task']=r.get("task","").split("/")[-1]
offset = min(read('clock.jsonl'))[1]
def server_offset(local_time):
    return min(read('clock.jsonl'), key=lambda v: abs(v[2]-local_time))[1]
measures=read("measure.jsonl")
emit("review.csv", read("review.jsonl"))
emit("tasks.csv", list(tasks.values()))
emit("clock.csv",[dict(rtt_ms=latency,server_ahead_ms=delta,local_time=ts) for latency,delta,ts in read("clock.jsonl")])
by_name={v["name"]:k for k,v in tasks.items()}
windows=[]
for r in ui:
    if (r["tag"]=="init" and r["local"]) or r["tag"] in {"receive-retry","receive-action","dedicated","preserve","review-driver"}:
        task=r['task'] or by_name.get(r.get("name"))
        if task:windows.append((r["t"],task))
def local_task(ts):
    return next((task for start,task in reversed(windows) if start<=ts<start+(600000 if tasks.get(task, {}).get("name","").startswith(("R2 ·", "R3 ·")) else 180000)),None)
marks=set()
for item in select(ui,tag="ui-measures"):
    for op,ms,t in item["measures"]:
        task=local_task(t)
        if task: marks.add((task,t,op,ms))
emit("marks.csv",[dict(trace_id=tid,name=tasks[tid]["name"],op=op,start=t,end=t+ms,ms=ms)
                  for tid,t,op,ms in sorted(marks,key=lambda m:m[1])])
node=[]
for s in (raw/"node.log").read_text().splitlines():
    m=re.search(r'task="?([0-9a-f-]{36})',s)
    if not m or m[1] not in tasks: continue
    fields=dict(re.findall(r'(\w+)="?([\w.-]+)',s))
    task=m[1]
    node.append(dict(trace_id=task,name=tasks[task]['name'],t=round(float(s.split()[0])*1000),
                     op=fields.get("op"),action=fields.get("action"),ms=fields.get("ms"),ok=fields.get("ok"),
                     **{key:fields.get(key) for key in ("seed","files","index_wait_ms","seed_wait_ms","index_ms","seed_ms","walk_ms","sync_ms","stamps_ms","rebase_onto","prewarm_ms","upper_ms","collision_ms","proof_ms","trial_ms","peers")}))
emit("node.csv",node)
metrics=[]
for r in read("metrics.jsonl"):
    meta=r["metadata_json"]
    begin=round(datetime.datetime.fromisoformat(r['created_at']).replace(tzinfo=datetime.timezone.utc).timestamp()*1000)
    metrics.append(dict(trace_id=r["task_id"],name=tasks.get(r["task_id"],{}).get("name"),stage=r["stage"],
                        transaction_time=begin,ms=r["duration_ms"],outcome=r["outcome"],snapshot_id=meta.get("snapshot_id"),
                        old=next(iter(meta.get("before",{}).values()),None),new=next(iter(meta.get("after",{}).values()),None),
                        control_rss_mib=round(meta.get("process",{}).get("rss_bytes",0)/1048576,1) or None))
emit('control.csv',metrics)
turns=[]
for task,row in sorted(tasks.items(),key=lambda x:x[1]['created_at']):
    posts=select(provider,task=task,phase="received")
    requests=sorted({e["prompt"]:e for e in reversed(posts)}.values(),key=lambda r:r["t"])
    sent=[e['t'] for e in ui if e['task']==task and e["tag"] in ('submit','follow')]
    for idx,req in enumerate(requests):
        t=req["t"]
        next_start=requests[idx+1]['t'] if idx+1<len(requests) else 2**60
        if idx==0:
            click=first(ui,tag="init",name=row["name"])
            entered=first(ui,tag="entered",task=task)
        else: click=entered=None
        submit = next((s for s in sent if (requests[idx - 1]["t"] if idx else 0) < s + offset <= t),None)
        events=[e for e in provider if e.get('task')==task and t<=e['t']<next_start]
        outcome=next((e for e in events if e["phase"] in ('succeeded','failed','interrupted')), {})
        stop=outcome.get("t")
        start=(click or submit)+offset if click or submit else t
        ops=[e for e in node if e["trace_id"]==task and start-500<=e['t']<next_start]
        first_read=first(events,phase="end",tool="Read")
        first_write=first(events,phase="end",tool="Edit")
        shells=select(events,phase="end",tool="Bash")
        tests="+".join(m[1] for e in shells if (m:=re.search(r'(\d+) passed',e.get('result',''))))
        checkpoint=next((e for e in ops if e["action"]=='checkpoint' and stop and e["t"]>=stop),{})
        turns.append(dict(trace_id=task,name=row["name"],turn=idx+1,init=click,submit=submit,provider=t,finish=stop,
                         session=req.get("sid","")[:14],adapt=bool(select(events,phase='adapt')),
                         outcome=outcome.get('phase'),posts=sum(1 for event in posts if event["prompt"]==req["prompt"]),
                         enter_ms=gap(click,entered),init_submit_ms=gap(click,submit),
                         init_provider_ms=gap(click,t-offset),submit_provider_ms=gap(submit,t-offset),
                         init_read_ms=gap(click,first_read-offset if first_read else None),
                         first_text_ms=gap(t,first(events,phase="text")),
                         first_text_ui_ms=gap(click,first(ui,tag="first-ui",task=task)),
                         last_text_ui_ms=gap(click,first(ui,tag="test-ui",task=task)),
                         read_ms=gap(t,first_read),write_ms=gap(t,first_write),git_status_ms=(shells or [{}])[0].get('ms'),
                         execution_ms=gap(t,stop),tests=tests,checkpoint_ms=checkpoint.get("ms"),seal_delay=gap(stop,checkpoint.get('t')),
                         snapshot_ms=first(ops,"ms",op="task.snapshot_create"),prime_ms=first(ops,"ms",action="prime"),
                         prepare_ms=first(ops,"ms",action="prepare",op="task.joint"),
                         **resource(start,checkpoint.get('t') or stop or t)))
emit("turns.csv",turns)
emit("shadow.csv", [dict(version=e["version"],t=e["t"],candidate=e["candidate"],
                         failed="|".join(e["failed"]),stats=e["stats"]) for e in provider if e["phase"]=="shadow"])
if (raw/"replay.jsonl").exists():
    emit("replay.csv",read("replay.jsonl"))
screens = {e["key"]:e for e in select(ui,tag="shot") if (dest/"screens"/(e["key"]+".png")).is_file()}
emit("ui.csv", [dict(t=e["t"],screen=e["key"],visible_task=e["url"].rsplit("/",1)[-1],
                    errors=len(e["errors"])) for e in screens.values()])
emit("ui-events.csv", [dict(t=e["t"],event=e["tag"],trace_id=e["task"] or by_name.get(e.get("name")))
                      for e in ui if e["tag"] not in {"ui-measures","shot","pageerror","http_error"}])
if (raw/"desktop.jsonl").exists():
    rows=[]
    for r in read("desktop.jsonl"):
        if r['ts']<min(t['init'] for t in turns if t['init']):continue
        if r['op'] not in {"precheckout_scan","prepare","stage_delivery","reconcile","inspect_mapping","accept_input","resolve_conflict","stage_handoff","handoff","restore_backup","release"}:
            continue
        task_id=local_task(r['ts']) if r["op"] != "release" else None
        rows.append(dict(trace_id=task_id,name=tasks.get(task_id,{}).get("name"),start=r['ts'],end=r['ts']+round(r['us']/1000),op=r['op'],ok=r['ok'],ms=round(r['us']/1000),
                         **{k:round(v/1000,2) if v and not k.startswith("n_") else v for k in
                            ("n_files","n_read","n_reused_blobs","n_import_blobs","n_writes","git_import","verify_checkout","scan","preflight","file_install","verify_installed","install")
                            for v in [r.get("phases",{}).get(k)]}))
    emit("desktop.csv",rows)
    receipts=[]
    for turn in turns:
        tid=turn["trace_id"]
        if not turn["init"] or not any(r["tag"]=="init" and r.get("name")==turn["name"] and r.get("local") for r in ui):
            continue
        init=turn["init"]
        native=[r for r in rows if r["trace_id"]==tid and r["ok"]]
        scan=next(iter(select(native,op="precheckout_scan")),{})
        install=next((r for r in native if r["op"]=="reconcile" and r["n_writes"]),{})
        connected=next((t+ms for task,t,op,ms in sorted(marks,key=lambda m:m[1])
                        if task==tid and op=="collaboration.first-connect.total"),None)
        role,_,key,*_=turn['name'].split()
        shot=next((r["t"] for r in select(ui,tag="shot",key=role+"-"+key+"-received")),None)
        receipts.append(dict(trace_id=tid,name=turn["name"],input_ms=turn["init_submit_ms"],
            enter_ms=turn["enter_ms"],provider_ms=turn["init_provider_ms"],first_text_ui_ms=turn["first_text_ui_ms"],
            git_ms=turn["git_status_ms"],scan_ms=scan.get("ms"),import_ms=scan.get("git_import"),
            connect_ms=gap(init,connected),stage_ms=first(native,"ms",op="stage_delivery"),
            reconcile_ms=install.get("ms"),writes=install.get("n_writes"),
            installed_ms=gap(init,install.get("end")),screenshot_ms=gap(init,shot)))
    emit("receipts.csv",receipts)
emit('proofs.csv',[json.loads((raw/(name+'.json')).read_text()) for name in
                  ['S1','S2','S3','S4','S5','S6-prior','S6','S7','L1','L2-prior','L2','E1','E2','E3','F1','F2','F3','L4','L5','R1-A','R1-B','R1-S','R1-A-advanced','R1-B-advanced','R2-T','R3-U'] if (raw/(name+'.json')).exists()])
print("tasks",len(tasks),"turns",len(turns),"node",len(node),"events",len(metrics))

if (raw/"real-op.jsonl").exists():
    def ts(x):
        return round(datetime.datetime.fromisoformat(x).replace(tzinfo=datetime.timezone.utc).timestamp()*1000) if x else None
    rawjobs=read("real-jobs.jsonl")
    records=[]
    for event in read("real-op.jsonl"):
        tid=event["trace_id"]
        name=tasks[tid]["name"]
        n=event["turn"]
        t=event["provider"]
        end=event["idle"] or t
        init=first(ui,tag="init",name=name) if n==1 else None
        tag={1:"submit",2:"follow",3:"expert-decision",4:"resub-check"}.get(n)
        submit=first(ui,tag=tag,task=by_name["R1 · B · 子会话回执"] if n==3 else tid)
        skew=server_offset(submit or t)
        job=max((j for j in rawjobs if j["task_id"]==tid and j["kind"] is None and ts(j["started_at"]) and ts(j["started_at"])<=t),
                key=lambda j:ts(j["started_at"]))
        a,b,finish=[ts(job[k]) for k in ("created_at","started_at","finished_at")]
        begin=init+skew if init else a
        ops=[o for o in node if o["trace_id"]==tid and begin-250<=o["t"]<=(finish or end)+60000]
        seal=next((o for o in ops if o["action"]=="checkpoint" and o["t"]>=end-500),{})
        local=init and any(x.get("local") for x in select(ui,tag="init",name=name))
        connected=next((start+ms for task,start,op,ms in sorted(marks,key=lambda m:m[1])
                        if local and task==tid and op=="collaboration.first-connect.total"),None)
        native=[r for r in rows if local and r["trace_id"]==tid and r["ok"] and r["start"]>=init] if (raw/"desktop.jsonl").exists() else []
        install=next((r for r in native if r["op"]=="reconcile" and r["n_writes"]),{})
        records.append(dict(trace_id=tid,name=name,turn=n,init=init,submit=submit,submit_type=tag,offset_ms=skew,
            created=a,started=b,finish=finish,queue_ms=gap(a,b),job_status=job["status"],**{k:v for k,v in event.items() if k not in ("trace_id","turn")},
            first_text_ui_ms=gap(init,first(ui,tag='first-ui',task=tid)),enter_ms=gap(init,first(ui,tag="entered",task=tid)),init_provider_ms=gap(init,t-skew),submit_provider_ms=gap(submit,t-skew),
            **{"init_"+k+"_ms":gap(init,event[k]-skew if event[k] else None) for k in ("first_token","read","explicit_read","write","text","idle")},
            **{k+"_ms":gap(t,event[k]) for k in ("first_token","read","explicit_read","write","text","idle")},
            snapshot_ms=first(ops,"ms",op="task.snapshot_create"),capture_ms=first(ops,"ms",action="capture_initial"),
            prepare_ms=first(ops,"ms",op="task.joint",action="prepare"),checkpoint_ms=seal.get("ms"),seal_after_ms=gap(end,seal.get("t")),
            connect_ms=gap(init,connected),stage_ms=first(native,"ms",op="stage_delivery"),reconcile_ms=install.get("ms"),
            writes=install.get("n_writes"),installed_ms=gap(init,install.get("end")),idle_to_installed_ms=gap(end-skew,install.get("end")),
            **resource(begin,end)))
    emit("real.csv",sorted(records,key=lambda r:r["provider"]))
    emit("real-replay.csv",read("real-replay.jsonl")+read("advanced-replay.jsonl")+read("budget-replay.jsonl"))
    emit("real-shadow.csv",read("real-shadow.jsonl"))


def screen_status(name, errors):
    if name in {"P2-L2-history-protected","P3-E2-expired","P7-Q-restart","P3-C-interrupted"}:
        return "预期保护或中断"
    if name in {"P8-blocked","P12-conflict-after-restart","P12-L4-failed","P12-L4-end","P12-stale-review","R1-S-cache-held"}:
        return "排障现场，未通过"
    if name in {"R1-no-model","R1-A-create"}:
        return "旧任务加载失败，保留反例"
    if name in {"R1-evidence","P9-evidence","P8-evidence","P3-review-three"}:
        return "业务冲突证据"
    if name.startswith(("P8-","P12-")):
        return "故障轮过程记录"
    if errors:
        return "有告警，需单独核对"
    return "过程记录"

def write_screen_index(screens):
    rows=sorted(screens.values(),key=lambda r:r["t"])
    intro=[
        "# 客户端截图索引",
        "",
        f"共 {len(rows)} 张 Windows Tauri 原始截图，按采集时间排序。点击文件名查看原图。返回[验收报告](README.md)。",
        "",
        "任务列取当时路由中的 ID 前八位。弹出新建任务或站内信时，背景路由可能仍属于上一个任务。检查列记录可见错误元素的数目。页面文字、加载状态及业务结果还需分别核对。零个错误元素不代表该步骤已通过。",
        "",
        "P2 记录叠栈、基线与本机改动，P3 记录专家流程及取消，P4 至 P7 记录接收和中断，P8、P12 包含反例，P9、P13 为相应复测。R1、R2、R3 为真实 OpenCode。",
        "",
        "| 北京时间 | 原图 | 任务 | 检查 | 内容 |",
        "| --- | --- | --- | ---: | --- |",
    ]
    for row in rows:
        key=row["key"]
        ident=row["url"].rsplit("/",1)[-1][:8]
        stamp=datetime.datetime.fromtimestamp(row["t"]/1000,datetime.timezone(datetime.timedelta(hours=8)))
        errors=len(row["errors"])
        intro.append(f"| {stamp:%H时%M分%S秒} | [{key}](screens/{key}.png) | {ident} | {errors} | {screen_status(key,errors)} |")
    (dest/"screens.md").write_text("\n".join(intro)+"\n",encoding="utf-8")

write_screen_index(screens)
