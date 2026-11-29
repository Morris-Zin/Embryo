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
exec /usr/local/bin/nginx-entrypoint.sh
