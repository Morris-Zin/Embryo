#!/usr/bin/env bash
set -euo pipefail

render_voucher_write_limit() {
  local cap="${KHITMEE_VOUCHER_WRITE_CAP-2}"
  case "$cap" in
    2|3) printf 'limit_conn adr4_cashier_write %s;\n' "$cap" ;;
    *) echo "KHITMEE_VOUCHER_WRITE_CAP must be 2 or 3" >&2; return 2 ;;
  esac
}

if [[ "${1:-}" == "--render" ]]; then
  render_voucher_write_limit
  exit
fi

# Keep the stock entrypoint's variable allowlist and defaults.
render_voucher_write_limit >/tmp/khitmee-voucher-write-limit.inc
# The control still sends all three counter reads to cashier.
: > /tmp/khitmee-admission-http.inc
: > /tmp/khitmee-admission-server.inc
printf 'limit_conn adr4_cashier_search 1;\n' > /tmp/khitmee-recovery-limit.inc
printf 'set $upstream_pool cashier;\nproxy_pass http://cashier-server;\n' > /tmp/khitmee-counter-read.inc

if [[ "${KHITMEE_WRITE_ADMISSION_EXPERIMENT:-0}" == "1" ]]; then
  printf 'include /opt/khitmee/nginx-admission-http.conf;\n' > /tmp/khitmee-admission-http.inc
  printf 'include /opt/khitmee/nginx-admission-server.conf;\n' > /tmp/khitmee-admission-server.inc
  printf 'limit_conn adr9_recovery 1;\n' > /tmp/khitmee-recovery-limit.inc
  cat > /tmp/khitmee-counter-read.inc <<'EOF'
limit_conn adr9_counter_read 2;
set $upstream_pool counter-read;
proxy_pass http://counter-read-server;
EOF
fi

exec /usr/local/bin/nginx-entrypoint.sh
