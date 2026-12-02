# Desktop ERPNext oracle

The desktop parity stack uses Compose project `khitmee-oracle` at
`http://127.0.0.1:18087` in WSL distro `KhitmeeERPNext`.

## Host capacity

On 2026-12-02, the Windows host reported 15.7 GiB usable RAM and 4.27 GiB
free. There was no `%UserProfile%\.wslconfig`. WSL reported 7,787 MiB
RAM, 4,954 MiB available and 2,048 MiB swap. Docker reported 16 logical
CPUs. The `khitmeeperf.slice` cgroup limits its member containers to
2 GiB and two CPUs, while the VM has its own separate memory limit. The
oracle can run outside that slice within the current VM capacity. No WSL
configuration change or shutdown is needed.
