#!/usr/bin/env bash
set -Eeuo pipefail
python3 - <<'PY' > /srv/khitmee-w4-throughput/runs/effective-cgroup-limits-phase2.json
import json,subprocess
out={"slice":{},"containers":{}}
base="/sys/fs/cgroup/khitmeew4throughput.slice"
for f in ["cpu.max","memory.max","memory.current","memory.swap.max","cpuset.cpus.effective"]:
    try: out["slice"][f]=open(base+"/"+f).read().strip()
    except FileNotFoundError: pass
try:
    out["slice"]["systemd_AllowedCPUs"]=subprocess.check_output(["systemctl","show","khitmeew4throughput.slice","-p","AllowedCPUs","--value"],text=True).strip()
    out["slice"]["systemd_MemoryMax"]=subprocess.check_output(["systemctl","show","khitmeew4throughput.slice","-p","MemoryMax","--value"],text=True).strip()
    out["slice"]["systemd_MemorySwapMax"]=subprocess.check_output(["systemctl","show","khitmeew4throughput.slice","-p","MemorySwapMax","--value"],text=True).strip()
except Exception:
    pass
for line in subprocess.check_output(["docker","ps","--filter","name=khitmee-w4-throughput","--format","{{.Names}} {{.ID}}"],text=True).splitlines():
    name,cid=line.split(None,1)
    fullid=subprocess.check_output(["docker","inspect","-f","{{.Id}}",cid],text=True).strip()
    pid=subprocess.check_output(["docker","inspect","-f","{{.State.Pid}}",cid],text=True).strip()
    rel=open(f"/proc/{pid}/cgroup").read().split("::",1)[1].strip()
    cgroup="/sys/fs/cgroup"+rel
    row={"id":fullid,"cgroup":rel,"memory_limit_bytes":subprocess.check_output(["docker","inspect","-f","{{.HostConfig.Memory}}",cid],text=True).strip()}
    for f in ["memory.max","memory.current","cpu.max"]:
        try: row[f]=open(cgroup+"/"+f).read().strip()
        except FileNotFoundError: pass
    out["containers"][name]=row
print(json.dumps(out,indent=2,sort_keys=True))
PY
cat /srv/khitmee-w4-throughput/runs/effective-cgroup-limits-phase2.json
