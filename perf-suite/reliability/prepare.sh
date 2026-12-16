#!/usr/bin/env bash
set -euo pipefail
sidecar=(docker run --rm -i --network khitmee-perf_default --volumes-from khitmee-perf-backend-1
         -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops -w /home/frappe/frappe-bench/sites
         frappe/erpnext:v16.60.0)
"${sidecar[@]}" /home/frappe/frappe-bench/env/bin/python - <<'PY'
import frappe,datetime
from khitmee_ops.profit_summary.store import ensure_day_state
frappe.init(site="bench-loadtest.localhost")
frappe.connect()
start=min(datetime.date(2025,11,26),datetime.date.today()-datetime.timedelta(days=366))
for i in range((datetime.date.today()-start).days+1):
    ensure_day_state("Khit Me Distribution",str(start+datetime.timedelta(days=i)))
frappe.db.commit()
PY
"${sidecar[@]}" bench --site bench-loadtest.localhost khitmee-prepare-profit-summary
