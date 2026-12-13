#!/usr/bin/env bash
set -Eeuo pipefail
UNIT=/etc/systemd/system/khitmeew4throughput.slice
cat > "$UNIT" <<'EOF'
[Unit]
Description=Khitmee wave4 cashier-throughput private 2 vCPU / 2 GiB boundary

[Slice]
AllowedCPUs=9,11
CPUQuota=200%
MemoryMax=2G
MemorySwapMax=0
EOF
systemctl daemon-reload
systemctl start khitmeew4throughput.slice
systemctl set-property khitmeew4throughput.slice AllowedCPUs=9,11 CPUQuota=200% MemoryMax=2G MemorySwapMax=0 >/dev/null
printf 'cpu.max=%s memory.max=%s cpuset=%s\n' "$(cat /sys/fs/cgroup/khitmeew4throughput.slice/cpu.max)" "$(cat /sys/fs/cgroup/khitmeew4throughput.slice/memory.max)" "$(cat /sys/fs/cgroup/khitmeew4throughput.slice/cpuset.cpus.effective)"
