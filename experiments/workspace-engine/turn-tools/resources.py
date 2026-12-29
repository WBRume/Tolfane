"""Lightweight QA sampling. Reads kernel counters only."""
import json,time,os
from pathlib import Path

def fields(path):
    return {l.split(':')[0]:int(l.split(':')[1].split()[0]) for l in Path(path).read_text().splitlines() if ':' in l and l.split(':')[1].split() and l.split(':')[1].split()[0].isdigit()}

while True:
    m=fields('/proc/meminfo')
    item=dict(t=time.time_ns()//1000000,available_kib=m['MemAvailable'],swap_free_kib=m['SwapFree'],
              cpu=list(map(int,Path('/proc/stat').read_text().splitlines()[0].split()[1:9])),
              disk=list(map(int,Path('/sys/block/vda/stat').read_text().split()))[:11])
    for name in ['traceforge-workspace-agent.service','traceforge-opencode.service']:
        try:
            group=Path('/sys/fs/cgroup/system.slice')/name
            if (group/'host').is_dir():group=group/'host'
            p=Path('/proc')/(group/'cgroup.procs').read_text().split()[0]
            item[name]=dict(pid=p.name,rss_kib=fields(p/'status')['VmRSS'],cpu_ticks=sum(map(int,(p/'stat').read_text().split()[13:15])),io=fields(p/'io'))
        except (OSError,IndexError,KeyError):pass
    print(json.dumps(item),flush=True)
    time.sleep(1)
