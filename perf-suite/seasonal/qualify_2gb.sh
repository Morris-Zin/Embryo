#!/usr/bin/env bash
set -Eeuo pipefail

# Docker Compose commands in this unattended entry point must never inherit
# an open terminal stdin; otherwise docker compose can wait forever.
exec </dev/null

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PERF_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd -- "$PERF_ROOT/.." && pwd)"
DOCKER_DIR="$PERF_ROOT/docker"
PROJECT="khitmee-perf"
PINNED_FIXTURE_SHA="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["sha256"])' "$SCRIPT_DIR/acceptance-fixture.json")"
DEFAULT_FIXTURE="/srv/khitmee-lab/operator/fixtures/${PINNED_FIXTURE_SHA}.tar.gz"
DEFAULT_ACTORS="/srv/khitmee-lab/operator/year-actors/8f17a82b728ccb5b5720c805ac84f0e0986fd497b204652e782296ee2b81e20a/seasonal-actor-env.json"
DEFAULT_MANIFEST="/srv/khitmee-lab/operator/year-actors/8f17a82b728ccb5b5720c805ac84f0e0986fd497b204652e782296ee2b81e20a/seed_manifest.json"

RUNTIME_PROFILE="adr-2gb-guest"
SEASONAL_PROFILE_VALUE="${SEASONAL_PROFILE:-smoke}"
FIXTURE="$DEFAULT_FIXTURE"
FIXTURE_SHA="$PINNED_FIXTURE_SHA"
FIXTURE_MANIFEST=""
ACTORS="$DEFAULT_ACTORS"
MANIFEST="$DEFAULT_MANIFEST"
OWNER="seasonal_harness"
APP_TREE="$REPO_ROOT"
APP_REF=""
PREFLIGHT_ONLY=0
ORACLE_BEFORE_COMMAND=""
ORACLE_COMMAND=""
CGROUP_PARENT="/sys/fs/cgroup/khitmeeperf.slice"
ENVIRONMENT_ATTESTATION=""
STEADY_RATE=""
SERIES_PLAN=""
SERIES_SLOT=""
ADR0006_LARGE_SALE_AMENDMENT=0
WRITE_CAP=2
SKIP_RESTORE=0

usage() {
  cat <<'EOF'
Usage: bash perf-suite/seasonal/qualify_2gb.sh [options]

One-command isolated 2 GiB seasonal qualification on the KhitmeeERPNext WSL stack.

Options:
  --seasonal-profile smoke|acceptance           Workload length (default smoke)
  --steady-rate 100|125                         One restored acceptance hour at this total voucher rate
                                               Five passing sealed runs at each rate are required for steady-series credit
                                               (radical-2gb also accepts diagnostic stress rates 150|200|250|300)
  --series-plan PATH --series-slot 1..10        Use one original slot in an owner-controlled steady-series-plan.json
                                               The plan directory also receives the protected run artifacts
  --adr0006-large-sale-amendment                Diagnostic only: apply ≤4 s p95 for 200-line sales on both clocks
  --runtime-profile adr-2gb-guest|adr0009-control|adr0009-write-admission|radical-2gb
                                               Only adr-2gb-guest can qualify under the frozen resource envelope;
                                               radical-2gb selects the 6-service Rust khitmee-edge profile
  --skip-restore                                Diagnostic only (radical-2gb): skip cold fixture restore and reuse seeded volumes
  --write-cap 2|3                               Write slots for ADR 0009 admission (default 2)
  --fixture PATH                                Pinned cold-volume fixture archive
  --fixture-sha SHA256                          Expected archive digest for diagnostic alternate fixtures; qualification remains pinned
  --fixture-manifest PATH                       Archive manifest (default companion beside --fixture)
  --actors PATH                                 JSON actor environment for the pinned fixture
  --seed-manifest PATH                          Pinned seed manifest
  --owner NAME                                  Lease owner (default seasonal_harness)
  --app-tree PATH                               Clean git checkout containing apps/khitmee_ops (default this checkout)
  --app-ref REF                                 Commit/ref inside --app-tree to deploy (default HEAD)
  --preflight                                   Run one idle end-to-end request of each class, then stop before load
  --oracle-before-command CMD                   Capture opening stock state after deployment and before load
                                               Required for a steady run to qualify
  --oracle-command CMD                          Paired stock-oracle command; writes oracle-evidence.json in the artifact dir
                                                Steady evidence must report order_scope=source-ledger-matched
                                               Steady receipts include app_commit_sha and fixture_sha256 from the oracle run
                                               For steady runs, write the native export and its filters to
                                               ORACLE_STOCK_CSV and ORACLE_STOCK_CSV_FILTERS (filters and actor_user)
                                               Use stock_export_from_checkpoint.py with a fresh native detail checkpoint
  --cgroup-parent PATH                          ADR parent cgroup to attest (default /sys/fs/cgroup/khitmeeperf.slice)
  --environment-attestation PATH                Owner-attested host environment JSON

Set SEASONAL_BACKGROUND_SALE_MIN_LINES=100 for a queued ADR 0009 comparison.
The default and all --steady-rate runs use synchronous posting.

Owner environment attestation procedure:
  1. Copy perf-suite/seasonal/environment-attestation.example.json outside the repo.
  2. The environment owner fills guest.host_identity and guest.vm_identity from
     hypervisor/host inventory, and vcpus, assigned_memory_mib and swap_mib from
     the actual VM/WSL assignment. Qualification accepts exactly 2, 2048 and 0.
  3. Fill load_generator.host_identity and load_generator.address from the
     separate machine that runs k6. The address must be the host used in
     K6_DOCKER_HOST (for example tcp://builder.example:2375 uses builder.example).
  4. Pass the completed file with --environment-attestation. Missing,
     inconsistent, or diagnostic-only evidence can never produce GO.
EOF
}

while (($#)); do
  case "$1" in
    --runtime-profile) RUNTIME_PROFILE="${2:?}"; shift 2 ;;
    --runtime-profile=*) RUNTIME_PROFILE="${1#*=}"; shift ;;
    --seasonal-profile) SEASONAL_PROFILE_VALUE="${2:?}"; shift 2 ;;
    --seasonal-profile=*) SEASONAL_PROFILE_VALUE="${1#*=}"; shift ;;
    --steady-rate) STEADY_RATE="${2:?}"; shift 2 ;;
    --steady-rate=*) STEADY_RATE="${1#*=}"; shift ;;
    --series-plan) SERIES_PLAN="${2:?}"; shift 2 ;;
    --series-slot) SERIES_SLOT="${2:?}"; shift 2 ;;
    --adr0006-large-sale-amendment) ADR0006_LARGE_SALE_AMENDMENT=1; shift ;;
    --write-cap) WRITE_CAP="${2:?}"; shift 2 ;;
    --write-cap=*) WRITE_CAP="${1#*=}"; shift ;;
    --fixture) FIXTURE="${2:?}"; shift 2 ;;
    --fixture=*) FIXTURE="${1#*=}"; shift ;;
    --fixture-sha) FIXTURE_SHA="${2:?}"; shift 2 ;;
    --fixture-sha=*) FIXTURE_SHA="${1#*=}"; shift ;;
    --fixture-manifest) FIXTURE_MANIFEST="${2:?}"; shift 2 ;;
    --fixture-manifest=*) FIXTURE_MANIFEST="${1#*=}"; shift ;;
    --actors) ACTORS="${2:?}"; shift 2 ;;
    --actors=*) ACTORS="${1#*=}"; shift ;;
    --seed-manifest) MANIFEST="${2:?}"; shift 2 ;;
    --seed-manifest=*) MANIFEST="${1#*=}"; shift ;;
    --owner) OWNER="${2:?}"; shift 2 ;;
    --owner=*) OWNER="${1#*=}"; shift ;;
    --app-tree) APP_TREE="${2:?}"; shift 2 ;;
    --app-tree=*) APP_TREE="${1#*=}"; shift ;;
    --app-ref) APP_REF="${2:?}"; shift 2 ;;
    --app-ref=*) APP_REF="${1#*=}"; shift ;;
    --preflight) PREFLIGHT_ONLY=1; shift ;;
    --skip-restore) SKIP_RESTORE=1; shift ;;
    --oracle-before-command) ORACLE_BEFORE_COMMAND="${2:?}"; shift 2 ;;
    --oracle-before-command=*) ORACLE_BEFORE_COMMAND="${1#*=}"; shift ;;
    --oracle-command) ORACLE_COMMAND="${2:?}"; shift 2 ;;
    --oracle-command=*) ORACLE_COMMAND="${1#*=}"; shift ;;
    --cgroup-parent) CGROUP_PARENT="${2:?}"; shift 2 ;;
    --cgroup-parent=*) CGROUP_PARENT="${1#*=}"; shift ;;
    --environment-attestation) ENVIRONMENT_ATTESTATION="${2:?}"; shift 2 ;;
    --environment-attestation=*) ENVIRONMENT_ATTESTATION="${1#*=}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$RUNTIME_PROFILE" in
  adr-2gb-guest|adr0009-control|adr0009-write-admission) ;;
  radical-2gb)
    if [[ ! -x "/srv/khitmee-perf/bin/khitmee-edge" ]]; then
      echo "radical-2gb requires executable /srv/khitmee-perf/bin/khitmee-edge (build via: bash tools/dev_fast_sync.sh rust --profile release)" >&2
      exit 2
    fi
    ;;
  gunicorn-1x12|gunicorn-2x1)
    echo "Gunicorn profiles are legacy topology overrides; select an ADR 0004/0009 guest profile" >&2
    exit 2 ;;
  *) echo "invalid runtime profile: $RUNTIME_PROFILE" >&2; exit 2 ;;
esac
if [[ "$SKIP_RESTORE" == 1 && "$RUNTIME_PROFILE" != "radical-2gb" ]]; then
  echo "--skip-restore is diagnostic-only and requires --runtime-profile radical-2gb" >&2
  exit 2
fi
case "$WRITE_CAP" in
  2) ;;
  3) [[ "$RUNTIME_PROFILE" == "adr0009-write-admission" ]] || { echo "write cap 3 requires ADR 0009 write admission" >&2; exit 2; } ;;
  *) echo "write cap must be 2 or 3" >&2; exit 2 ;;
esac
if [[ "$ADR0006_LARGE_SALE_AMENDMENT" == 1 && ( -z "$STEADY_RATE" || "$PREFLIGHT_ONLY" == 1 ) ]]; then
  echo "ADR 0006 large-sale amendment requires a measured --steady-rate hour" >&2
  exit 2
fi
export SEASONAL_ADR0006_LARGE_SALE_AMENDMENT="$ADR0006_LARGE_SALE_AMENDMENT"
SEASONAL_STEADY_TARGET_RATE=0
SEASONAL_BACKGROUND_SALE_MIN_LINES="${SEASONAL_BACKGROUND_SALE_MIN_LINES:-0}"
if [[ -n "$STEADY_RATE" ]]; then
  case "$STEADY_RATE" in
    100) SEASONAL_REGULAR_VOUCHERS_PER_MINUTE=88 ;;
    125) SEASONAL_REGULAR_VOUCHERS_PER_MINUTE=110 ;;
    150|200|250|300)
      [[ "$RUNTIME_PROFILE" == "radical-2gb" ]] || { echo "steady rate must be 100 or 125 total vouchers/min" >&2; exit 2; }
      SEASONAL_REGULAR_VOUCHERS_PER_MINUTE=$(( STEADY_RATE * 88 / 100 ))
      ;;
    *) echo "steady rate must be 100 or 125 total vouchers/min" >&2; exit 2 ;;
  esac
  if [[ "${SEASONAL_PREAUTHENTICATE_ACTORS:-0}" == 1 ]]; then
    echo "steady qualification requires an independent session for each active client" >&2
    exit 2
  fi
  if [[ "${SEASONAL_MANAGER_TARGET_URL:-}" =~ [^[:space:]] ]]; then
    echo "steady qualification requires managers to use the same benchmark target as cashiers" >&2
    exit 2
  fi
  SEASONAL_PROFILE_VALUE=acceptance
  if [[ "$RUNTIME_PROFILE" == "radical-2gb" ]]; then
    SEASONAL_BASELINE_DURATION="${SEASONAL_BASELINE_DURATION:-60m}"
  else
    SEASONAL_BASELINE_DURATION=60m
  fi
  export SEASONAL_REGULAR_VOUCHERS_PER_MINUTE SEASONAL_BASELINE_DURATION SEASONAL_BASELINE_ONLY=1
  SEASONAL_STEADY_TARGET_RATE="$STEADY_RATE"
  SEASONAL_BACKGROUND_SALE_MIN_LINES=0
  export SEASONAL_EXPORT_TIMEOUT_SECONDS=3500
fi
case "$SEASONAL_BACKGROUND_SALE_MIN_LINES" in
  0) ;;
  100) [[ "$RUNTIME_PROFILE" == adr0009-* ]] || { echo "queued posting requires an ADR 0009 runtime profile" >&2; exit 2; } ;;
  *) echo "SEASONAL_BACKGROUND_SALE_MIN_LINES must be 0 or 100" >&2; exit 2 ;;
esac
export SEASONAL_STEADY_TARGET_RATE SEASONAL_BACKGROUND_SALE_MIN_LINES
export KHITMEE_VOUCHER_WRITE_CAP="$WRITE_CAP"
case "$SEASONAL_PROFILE_VALUE" in smoke|acceptance) ;; *) echo "invalid seasonal profile" >&2; exit 2 ;; esac
[[ -f "$FIXTURE" ]] || { echo "pinned fixture missing: $FIXTURE" >&2; exit 2; }
if [[ -z "$FIXTURE_MANIFEST" ]]; then
  if [[ "$FIXTURE" == *.tar.gz ]]; then
    FIXTURE_MANIFEST="${FIXTURE%.tar.gz}.manifest.json"
  else
    FIXTURE_MANIFEST="${FIXTURE}.manifest.json"
  fi
fi
[[ -f "$FIXTURE_MANIFEST" ]] || { echo "pinned fixture manifest missing: $FIXTURE_MANIFEST" >&2; exit 2; }
[[ -f "$ACTORS" ]] || { echo "actor environment missing: $ACTORS" >&2; exit 2; }
[[ -f "$MANIFEST" ]] || { echo "seed manifest missing: $MANIFEST" >&2; exit 2; }
if [[ -n "${WSL_DISTRO_NAME:-}" && "$WSL_DISTRO_NAME" != "KhitmeeERPNext" ]]; then
  echo "run inside the dedicated Linux guest or WSL distro KhitmeeERPNext" >&2
  exit 2
fi
command -v docker >/dev/null && docker info >/dev/null 2>&1 || { echo "Docker is unavailable" >&2; exit 2; }

# Lease operations must share the Windows-side autoloop lock directory. WSL's
# native /tmp lock directory is a different coordination domain and must not be
# used for khitmee-perf when this checkout is on a /mnt/<drive> filesystem.
if [[ "${WSL_DISTRO_NAME:-}" == "KhitmeeERPNext" || "$REPO_ROOT" == /mnt/* ]]; then
  command -v wslpath >/dev/null 2>&1 || { echo "NO-GO: wslpath is unavailable; cannot use Windows lease interop" >&2; exit 2; }
  WINDOWS_PYTHON="$(command -v python.exe 2>/dev/null || true)"
  [[ -n "$WINDOWS_PYTHON" ]] || { echo "NO-GO: python.exe is unavailable in WSL; cannot use Windows lease interop" >&2; exit 2; }
  WINDOWS_REPO_ROOT="$(wslpath -w "$REPO_ROOT")" || { echo "NO-GO: cannot convert repo path for Windows lease interop" >&2; exit 2; }
  [[ -n "$WINDOWS_REPO_ROOT" && "$WINDOWS_REPO_ROOT" != /mnt/* ]] || { echo "NO-GO: invalid Windows repo path from wslpath" >&2; exit 2; }
  LEASE_CMD=("$WINDOWS_PYTHON" -B "${WINDOWS_REPO_ROOT}/tools/autoloop/cli.py")
  LEASE_DOMAIN="windows-interop"
else
  LEASE_CMD=(python3 -B "$REPO_ROOT/tools/autoloop/cli.py")
  LEASE_DOMAIN="wsl-native"
fi
lease_cli() {
  "${LEASE_CMD[@]}" lease "$@"
}

STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN_ID="qualify-${RUNTIME_PROFILE}-cap${WRITE_CAP}-${STEADY_RATE:-$SEASONAL_PROFILE_VALUE}-${STAMP}"
ARTIFACT_DIR="$PERF_ROOT/results/${RUN_ID}"
if [[ -n "$SERIES_PLAN" || -n "$SERIES_SLOT" ]]; then
  if [[ -z "$STEADY_RATE" || "$PREFLIGHT_ONLY" != 0 || "$ADR0006_LARGE_SALE_AMENDMENT" != 0 ||
        "$FIXTURE_SHA" != "$PINNED_FIXTURE_SHA" ||
        ! "$SERIES_SLOT" =~ ^([1-9]|10)$ || "$SERIES_PLAN" != /*/steady-series-plan.json ||
        ! -f "$SERIES_PLAN" || -L "$SERIES_PLAN" ||
        "$(realpath -- "$SERIES_PLAN")" != "$SERIES_PLAN" || "$RUNTIME_PROFILE" != adr-2gb-guest ]]; then
    echo "Steady series needs an explicit 100/125 rate, its original full-hour mode, a canonical plan path and slot 1..10." >&2
    exit 2
  fi
  ARTIFACT_DIR="${SERIES_PLAN%/*}/${RUN_ID}"
fi
mkdir -p "$PERF_ROOT/results"
if ! mkdir "$ARTIFACT_DIR"; then
  echo "Could not create a fresh qualification evidence directory: $ARTIFACT_DIR" >&2
  exit 2
fi
exec > >(tee -a "$ARTIFACT_DIR/qualify.log") 2>&1

echo "[$STAMP] seasonal qualification run $RUN_ID"
echo "Artifacts: $ARTIFACT_DIR"

APP_TREE_METADATA="$ARTIFACT_DIR/app-tree.json"
APP_TREE_MATERIALIZED="$ARTIFACT_DIR/app-tree-materialized"
APP_TREE_MATERIALIZED_PARENT=""
remove_materialized_tree() {
  if [[ -n "$APP_TREE_MATERIALIZED_PARENT" && "$APP_TREE_MATERIALIZED_PARENT" == /tmp/khitmee-seasonal-app-tree.* ]]; then
    rm -rf -- "$APP_TREE_MATERIALIZED_PARENT" >/dev/null 2>&1 || true
  fi
}
if [[ "$REPO_ROOT" == /mnt/* ]]; then
  # Windows-mounted filesystems report every extracted regular file as executable.
  # Materialize the git archive on a Linux filesystem instead; deploy_candidate copies
  # those mode bits onto the ext4-backed /srv bind source before hashing the mount.
  APP_TREE_MATERIALIZED_PARENT="$(mktemp -d /tmp/khitmee-seasonal-app-tree.XXXXXX)"
  APP_TREE_MATERIALIZED="$APP_TREE_MATERIALIZED_PARENT/tree"
  # Remove it even if validation fails before the main cleanup trap is installed;
  # cleanup() below replaces this trap and removes it too.
  trap remove_materialized_tree EXIT INT TERM
fi
APP_REF_ARGS=()
if [[ -n "$APP_REF" ]]; then
  APP_REF_ARGS=(--ref "$APP_REF")
fi
if ! python3 -B "$SCRIPT_DIR/app_tree.py" \
  --checkout "$APP_TREE" \
  "${APP_REF_ARGS[@]}" \
  --output "$APP_TREE_METADATA" \
  --materialize-dir "$APP_TREE_MATERIALIZED" >"$ARTIFACT_DIR/app-tree.stdout" 2>"$ARTIFACT_DIR/app-tree.stderr"; then
  cat "$ARTIFACT_DIR/app-tree.stderr" >&2
  echo "NO-GO: candidate application tree failed validation/materialization" >&2
  exit 2
fi
echo "Candidate app tree evidence: $APP_TREE_METADATA"

PERF_LEASE_TOKEN=""
TIMING_LEASE_TOKEN=""
PERF_LEASE_GENERATION=""
TIMING_LEASE_GENERATION=""
RENEW_PID=""
GUEST_SAMPLER_PID=""
TEMP_SCRIPT_PATHS=()
SERIES_INPUTS_RECORDED=0

run_bash_script() {
  local script="$1"
  shift
  if grep -q $'\r' "$script"; then
    # TEMPORARY until the autoloop_meta *.sh text eol=lf normalization reaches
    # this branch: execute an LF-only copy beside the original so scripts that
    # derive paths from BASH_SOURCE still resolve the correct directory.
    echo "TEMPORARY CRLF fallback for $script" >&2
    local tmp="$(dirname "$script")/.$(basename "$script").lf-tmp.$$"
    tr -d '\r' <"$script" >"$tmp"
    chmod +x "$tmp"
    TEMP_SCRIPT_PATHS+=("$tmp")
    bash "$tmp" "$@"
  else
    bash "$script" "$@"
  fi
}

stop_guest_sampler() {
  if [[ -n "$GUEST_SAMPLER_PID" ]]; then
    kill "$GUEST_SAMPLER_PID" >/dev/null 2>&1 || true
    wait "$GUEST_SAMPLER_PID" >/dev/null 2>&1 || true
    GUEST_SAMPLER_PID=""
  fi
}

release_run_lease() {
  local resource="$1" token="$2" generation="$3"
  local args=()
  if [[ -n "$generation" ]]; then
    args=(--receipt-generation "$generation")
  fi
  lease_cli release --resource "$resource" --owner "$OWNER" --token "$token" "${args[@]}" \
    >"$ARTIFACT_DIR/lease-${resource}-release.json" 2>/dev/null || true
}

cleanup() {
  local status=$?
  trap '' INT TERM
  stop_guest_sampler
  if [[ -n "$RENEW_PID" ]]; then
    kill "$RENEW_PID" >/dev/null 2>&1 || true
    wait "$RENEW_PID" >/dev/null 2>&1 || true
  fi
  if [[ -f "$ARTIFACT_DIR/foreign-load-start.json" && ! -f "$ARTIFACT_DIR/foreign-load-end.json" ]]; then
    python3 -B "$SCRIPT_DIR/foreign_load.py" --output "$ARTIFACT_DIR/foreign-load-end.json" >/dev/null 2>&1 || true
  fi
  if [[ -n "$TIMING_LEASE_TOKEN" ]]; then
    release_run_lease host-timing "$TIMING_LEASE_TOKEN" "$TIMING_LEASE_GENERATION"
  fi
  if [[ -n "$PERF_LEASE_TOKEN" ]]; then
    release_run_lease khitmee-perf "$PERF_LEASE_TOKEN" "$PERF_LEASE_GENERATION"
  fi
  if ((${#TEMP_SCRIPT_PATHS[@]})); then
    rm -f "${TEMP_SCRIPT_PATHS[@]}" >/dev/null 2>&1 || true
  fi
  rm -f "$PERF_ROOT/scripts/."*.lf-tmp.$$ "$PERF_ROOT/k6/."*.lf-tmp.$$ >/dev/null 2>&1 || true
  remove_materialized_tree
  if [[ "$status" == 0 && "$SERIES_INPUTS_RECORDED" == 1 ]]; then
    if ! python3 -B "$SCRIPT_DIR/qualification_series.py" seal-run "$ARTIFACT_DIR" "$MANIFEST" "$FIXTURE_MANIFEST" "$SERIES_SLOT"; then
      echo "Steady series evidence withheld: this individual run has no verified closure." >&2
    fi
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

acquire_run_lease() {
  local resource="$1" token_var="$2" generation_var="$3" lease_record token generation
  lease_record="$(lease_cli acquire --resource "$resource" --owner "$OWNER" --ttl 900)" || return 1
  token="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])' <<<"$lease_record")" || return 1
  printf -v "$token_var" '%s' "$token"
  if [[ -n "$SERIES_PLAN" ]]; then
    generation="$(python3 -B "$SCRIPT_DIR/series_lease.py" acquire "$resource" "$ARTIFACT_DIR" <<<"$lease_record")" || return 1
    printf -v "$generation_var" '%s' "$generation"
  else
    (umask 077; printf '%s\n' "$lease_record" >"$ARTIFACT_DIR/lease-${resource}.json")
  fi
}

renew_run_lease() {
  local resource="$1" token="$2"
  if [[ -n "$SERIES_PLAN" ]]; then
    lease_cli renew --resource "$resource" --owner "$OWNER" --token "$token" --ttl 900 \
      | python3 -B "$SCRIPT_DIR/series_lease.py" renew "$resource" "$ARTIFACT_DIR"
  else
    lease_cli renew --resource "$resource" --owner "$OWNER" --token "$token" --ttl 900
  fi
}

if ! acquire_run_lease khitmee-perf PERF_LEASE_TOKEN PERF_LEASE_GENERATION; then
  echo "NO-GO: khitmee-perf lease is unavailable through $LEASE_DOMAIN" >&2
  exit 5
fi
if ! acquire_run_lease host-timing TIMING_LEASE_TOKEN TIMING_LEASE_GENERATION; then
  echo "NO-GO: host-timing lease is unavailable through $LEASE_DOMAIN after acquiring khitmee-perf" >&2
  exit 5
fi
(
  umask 077
  while :; do
    sleep 240
    renew_ok=1
    renew_run_lease khitmee-perf "$PERF_LEASE_TOKEN" >>"$ARTIFACT_DIR/lease-renew.log" 2>&1 || renew_ok=0
    renew_run_lease host-timing "$TIMING_LEASE_TOKEN" >>"$ARTIFACT_DIR/lease-renew.log" 2>&1 || renew_ok=0
    if ((renew_ok == 0)); then
      : >"$ARTIFACT_DIR/lease-renew.failed"
    fi
  done
) &
RENEW_PID=$!
echo "Acquired khitmee-perf and host-timing leases as $OWNER through $LEASE_DOMAIN"

python3 -B "$SCRIPT_DIR/foreign_load.py" --output "$ARTIFACT_DIR/foreign-load-start.json" >"$ARTIFACT_DIR/foreign-load-start.stdout" 2>&1 || true

# Fail closed on foreign or duplicate compose containers. A hash-prefixed or
# otherwise noncanonical khitmee-perf container is evidence that another actor
# used the same Docker project outside this entry point; this script must not
# repair or adopt that state.
foreign_containers=()
declare -A canonical_seen=()
duplicate_containers=()
while IFS= read -r container_name; do
  [[ -n "$container_name" ]] || continue
  canonical="$container_name"
  if [[ "$container_name" =~ ^[0-9a-f]{12}[_-](khitmee-perf-.+)$ ]]; then
    foreign_containers+=("$container_name")
    canonical="${BASH_REMATCH[1]}"
  elif [[ ! "$container_name" =~ ^khitmee-perf- ]]; then
    foreign_containers+=("$container_name")
  fi
  canonical_seen["$canonical"]=$(( ${canonical_seen["$canonical"]:-0} + 1 ))
  if (( canonical_seen["$canonical"] > 1 )); then
    duplicate_containers+=("$container_name")
  fi
done < <(docker ps -a --filter name=khitmee-perf --format '{{.Names}}')
if ((${#foreign_containers[@]} || ${#duplicate_containers[@]})); then
  echo "NO-GO: refusing to start because foreign or duplicate khitmee-perf containers exist" >&2
  printf 'foreign: %s\n' "${foreign_containers[@]:-none}" >&2
  printf 'duplicate: %s\n' "${duplicate_containers[@]:-none}" >&2
  echo "Inspect ownership/coordination first; this script will not repair another actor's stack." >&2
  exit 3
fi

# Reserve only an explicitly planned steady-series slot. A duplicate or
# otherwise inadmissible slot must fail before the original cold restore.
if [[ -n "$SERIES_PLAN" ]]; then
  if ! python3 -B "$SCRIPT_DIR/qualification_series.py" record-inputs "$ARTIFACT_DIR" "$MANIFEST" "$FIXTURE_MANIFEST" "$SERIES_SLOT"; then
    echo "NO-GO: original steady-series slot could not be reserved." >&2
    exit 7
  fi
  SERIES_INPUTS_RECORDED=1
fi

if [[ "$RUNTIME_PROFILE" == "radical-2gb" && "$SKIP_RESTORE" == "1" ]]; then
  echo "Skipping cold fixture restore (--skip-restore diagnostic mode for radical-2gb)"
else
  # Refuse to touch the live project; down.sh performs its own live-state verification.
  run_bash_script "$PERF_ROOT/scripts/down.sh" >"$ARTIFACT_DIR/down.log" 2>&1

  echo "Restoring pinned fixture $FIXTURE_SHA"
  RESTORE_RUN_ARGS=()
  if [[ "$SERIES_INPUTS_RECORDED" == 1 ]]; then RESTORE_RUN_ARGS+=(--run-id "$RUN_ID"); fi
  python3 -B "$SCRIPT_DIR/fixture_restore.py" "$FIXTURE" \
    --expected-sha256 "$FIXTURE_SHA" \
    --fixture-manifest "$FIXTURE_MANIFEST" \
    --docker-dir "$DOCKER_DIR" \
    "${RESTORE_RUN_ARGS[@]}" \
    --output "$ARTIFACT_DIR/fixture-restore.json" | tee "$ARTIFACT_DIR/fixture-restore.stdout"
fi

echo "Starting isolated base stack; the selected candidate tree is deployed before migration"
if [[ "$RUNTIME_PROFILE" == "radical-2gb" ]]; then
  run_bash_script "$PERF_ROOT/scripts/up.sh" --profile 2gb-radical --with-khitmee-ops --skip-asset-precompress >"$ARTIFACT_DIR/up.log" 2>&1
else
  # Do not pass --with-khitmee-ops here: startup must not mount or migrate the
  # working checkout. deploy_candidate.py below mounts the exact materialized
  # tree, recreates the Python services, and performs the only khitmee_ops migration.
  run_bash_script "$PERF_ROOT/scripts/up.sh" --profile 2gb-guest >"$ARTIFACT_DIR/up.log" 2>&1
fi

SEASONAL_COMPOSE_FILES=(
  "$DOCKER_DIR/compose.base.yaml"
  "$DOCKER_DIR/profile-2gb-guest.yaml"
  "$DOCKER_DIR/khitmee-ops-2gb.yaml"
  "$DOCKER_DIR/khitmee-ops-guest.yaml"
)
DEPLOY_SERVICES=()
if [[ "$RUNTIME_PROFILE" == adr0009-* ]]; then
  SEASONAL_COMPOSE_FILES+=("$DOCKER_DIR/khitmee-sale-posting-guest.yaml")
  DEPLOY_SERVICES+=(--extra-service sale-posting)
fi
if [[ "$RUNTIME_PROFILE" == "adr0009-write-admission" ]]; then
  SEASONAL_COMPOSE_FILES+=("$DOCKER_DIR/khitmee-write-admission-guest.yaml")
  DEPLOY_SERVICES+=(--extra-service counter-read)
  export COUNTER_READ_GUNICORN_ARGS="--access-logfile=- --access-logformat='%({x-k6-request-id}i)s|%({x-k6-endpoint-class}i)s|%(m)s|%(U)s|%(q)s|%(s)s|%(D)s|%(p)s'"
fi
SEASONAL_COMPOSE_FILES+=("$SCRIPT_DIR/compose-observability.yaml")
for compose_file in "${SEASONAL_COMPOSE_FILES[@]}"; do
  [[ -f "$compose_file" ]] || { echo "missing seasonal compose file $compose_file" >&2; exit 2; }
done
DEPLOY_COMPOSE_ARGS=()
for compose_file in "${SEASONAL_COMPOSE_FILES[@]}"; do
  DEPLOY_COMPOSE_ARGS+=(--compose-file "$compose_file")
done

SITE_NAME_VALUE="$(python3 - "$DOCKER_DIR/.env" <<'PY'
import sys
for line in open(sys.argv[1], encoding='utf-8'):
    if line.startswith('SITE_NAME='):
        print(line.strip().split('=',1)[1]); break
else:
    print('bench-loadtest.localhost')
PY
)"

radical_resource_proof() {
  local out_path="$1"
  python3 - "$PROJECT" "$out_path" <<'PY_RADICAL_PROOF'
import json, pathlib, subprocess, sys

project, out_path = sys.argv[1], pathlib.Path(sys.argv[2])
MIB = 1024 ** 2
expected_running = {"db", "backend", "khitmee-edge", "redis-cache", "redis-queue", "frontend"}
ids = [x for x in subprocess.check_output(
    ["docker", "ps", "-aq", "--filter", f"label=com.docker.compose.project={project}"], text=True
).splitlines() if x]
infos = json.loads(subprocess.check_output(["docker", "inspect", *ids], text=True)) if ids else []
by_svc = {}
problems = []
for info in infos:
    svc = ((info.get("Config") or {}).get("Labels") or {}).get("com.docker.compose.service")
    by_svc.setdefault(svc, []).append(info)
    if (info.get("State") or {}).get("Running") and svc not in expected_running:
        problems.append(f"unexpected running service: {svc}")

rows = []
workload_limit_bytes = 0
for svc in sorted(expected_running | {"configurator"}):
    matches = by_svc.get(svc, [])
    if not matches:
        if svc in expected_running:
            problems.append(f"missing container for {svc}")
        continue
    info = sorted(matches, key=lambda x: x.get("Created") or "")[-1]
    state = info.get("State") or {}
    host = info.get("HostConfig") or {}
    mem = int(host.get("Memory") or 0)
    running = bool(state.get("Running"))
    parent = host.get("CgroupParent") or ""
    oom = bool(state.get("OOMKilled"))
    restarts = int(info.get("RestartCount") or 0)
    if svc in expected_running and not running:
        problems.append(f"{svc} is not running")
    if parent != "khitmeeperf.slice":
        problems.append(f"{svc} cgroup_parent={parent!r} != khitmeeperf.slice")
    if mem <= 0:
        problems.append(f"{svc} has no memory limit")
    if oom:
        problems.append(f"{svc} was OOMKilled")
    if restarts > 0:
        problems.append(f"{svc} restarted {restarts} times")
    if svc in expected_running:
        workload_limit_bytes += mem
    rows.append({
        "service": svc,
        "container": (info.get("Name") or "").lstrip("/"),
        "running": running,
        "memory_limit_bytes": mem,
        "memory_limit_mib": round(mem / MIB, 2),
        "cgroup_parent": parent,
        "restart_count": restarts,
        "oom_killed": oom,
    })

within_budget = (workload_limit_bytes / MIB) <= 1728.0
if not within_budget:
    problems.append(f"workload memory ceiling {workload_limit_bytes / MIB:.1f} MiB exceeds 1728 MiB")

result = {
    "passed": not problems,
    "measurement_passed": not problems,
    "within_budget": within_budget,
    "project": project,
    "runtime_profile": "radical-2gb",
    "workload_memory_limit_total_bytes": workload_limit_bytes,
    "workload_memory_limit_total_mib": round(workload_limit_bytes / MIB, 2),
    "workload_memory_budget_mib": 1728,
    "services": rows,
    "problems": problems,
}
out_path.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8")
print(json.dumps(result, indent=2, sort_keys=True))
sys.exit(0 if result["passed"] else 1)
PY_RADICAL_PROOF
}

if [[ "$RUNTIME_PROFILE" == "radical-2gb" ]]; then
  echo "Deploying materialized khitmee_ops tree and granting seasonal manager roles (radical-2gb)"
  if ! python3 - "$APP_TREE_METADATA" "$ACTORS" "$SITE_NAME_VALUE" "$PROJECT" "$DOCKER_DIR" <<'PY_RADICAL_DEPLOY' >"$ARTIFACT_DIR/candidate-deployment.stdout" 2>"$ARTIFACT_DIR/candidate-deployment.stderr"
import json, pathlib, shutil, subprocess, sys

meta_path, actors_path, site, project, docker_dir = sys.argv[1:6]
meta = json.loads(pathlib.Path(meta_path).read_text(encoding="utf-8"))
src = pathlib.Path(meta["materialized_app_path"]) / "apps" / "khitmee_ops"
dst = pathlib.Path("/srv/khitmee-perf/apps/khitmee_ops")
if src.is_dir():
    dst.mkdir(parents=True, exist_ok=True)
    for child in list(dst.iterdir()):
        if child.is_dir() and not child.is_symlink():
            shutil.rmtree(child)
        else:
            child.unlink()
    shutil.copytree(src, dst, symlinks=True, dirs_exist_ok=True)

actors = json.loads(pathlib.Path(actors_path).read_text(encoding="utf-8"))
managers = [actors[k] for k in (
    "SEASONAL_MANAGER_WAREHOUSE_USER",
    "SEASONAL_MANAGER_MONTHLY_USER",
    "SEASONAL_MANAGER_DETAIL_USER",
    "SEASONAL_MANAGER_EXPORT_USER",
)]
compose = [
    "docker", "compose", "--project-name", project, "--project-directory", docker_dir,
    "--env-file", str(pathlib.Path(docker_dir) / ".env"),
    "-f", str(pathlib.Path(docker_dir) / "compose.base.yaml"),
    "-f", str(pathlib.Path(docker_dir) / "profile-2gb-radical.yaml"),
]
subprocess.run(compose + ["exec", "-T", "backend", "bash", "-lc", "ls -1 apps > sites/apps.txt"], check=True)
role_py = """
import json, sys, frappe
site, emails = sys.argv[1], json.loads(sys.argv[2])
frappe.init(site=site, sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    for email in emails:
        user = frappe.get_doc("User", email)
        user.add_roles("Accounts User", "Accounts Manager")
    frappe.db.commit()
finally:
    frappe.destroy()
"""
subprocess.run(
    compose + ["exec", "-T", "-w", "/home/frappe/frappe-bench/sites", "backend",
               "/home/frappe/frappe-bench/env/bin/python", "-", site, json.dumps(managers)],
    input=role_py, text=True, check=True,
)
subprocess.run(compose + ["exec", "-T", "backend", "bench", "--site", site, "clear-cache"], check=True)
subprocess.run(compose + ["restart", "backend", "khitmee-edge"], check=True)
subprocess.run(compose + ["exec", "-T", "frontend", "nginx", "-s", "reload"], check=False)
print("RADICAL_DEPLOY_OK")
PY_RADICAL_DEPLOY
  then
    cat "$ARTIFACT_DIR/candidate-deployment.stderr" >&2
    exit 2
  fi
  for _ in $(seq 1 60); do
    if curl -fsS --max-time 5 "http://127.0.0.1:${PERF_EDGE_PORT:-18088}/healthz" 2>/dev/null | grep -q '"db_ok":true' &&
       curl -fsS --max-time 5 -H "Host: $SITE_NAME_VALUE" http://127.0.0.1:18086/api/method/ping >/dev/null 2>&1; then
      break
    fi
    sleep 1
  done
  curl -fsS --max-time 10 "http://127.0.0.1:${PERF_EDGE_PORT:-18088}/healthz" | grep -q '"db_ok":true'
  curl -fsS --max-time 10 -H "Host: $SITE_NAME_VALUE" http://127.0.0.1:18086/api/method/ping >/dev/null

  echo "Verifying effective container resource limits (radical-2gb)"
  radical_resource_proof "$ARTIFACT_DIR/resource-proof-before.json" || true
else
  echo "Deploying candidate khitmee_ops tree and running required migration"
  python3 -B "$SCRIPT_DIR/deploy_candidate.py" \
    --metadata "$APP_TREE_METADATA" \
    --docker-dir "$DOCKER_DIR" \
    --actors "$ACTORS" \
    --artifact-dir "$ARTIFACT_DIR" \
    --site "$SITE_NAME_VALUE" \
    --compose-project "$PROJECT" \
    --background-sale-min-lines "$SEASONAL_BACKGROUND_SALE_MIN_LINES" \
    "${DEPLOY_COMPOSE_ARGS[@]}" "${DEPLOY_SERVICES[@]}" \
    >"$ARTIFACT_DIR/candidate-deployment.stdout" 2>"$ARTIFACT_DIR/candidate-deployment.stderr" || {
      cat "$ARTIFACT_DIR/candidate-deployment.stderr" >&2
      exit 2
    }

  for _ in $(seq 1 90); do
    if curl -fsS --max-time 5 -H "Host: $SITE_NAME_VALUE" http://127.0.0.1:18086/api/method/ping >/dev/null 2>&1; then
      break
    fi
    sleep 2
  done
  curl -fsS --max-time 10 -H "Host: $SITE_NAME_VALUE" http://127.0.0.1:18086/api/method/ping >/dev/null

  echo "Verifying effective container resource limits"
  python3 -B "$SCRIPT_DIR/resource_proof.py" --runtime-profile "$RUNTIME_PROFILE" --output "$ARTIFACT_DIR/resource-proof-before.json" || true
fi
RESOURCE_MEASUREMENT_OK="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("measurement_passed") is True)' "$ARTIFACT_DIR/resource-proof-before.json" 2>/dev/null || printf False)"
if [[ "$RESOURCE_MEASUREMENT_OK" != "True" ]]; then
  echo "NO-GO: cannot prove effective container resource limits; refusing workload" >&2
  exit 4
fi
if [[ "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("within_budget") is True)' "$ARTIFACT_DIR/resource-proof-before.json" 2>/dev/null || printf False)" != "True" ]]; then
  echo "Runtime profile is outside the ADR workload budget; continuing only as informative non-qualification evidence." >&2
fi

echo "Attesting ADR guest envelope before workload"
python3 -B "$SCRIPT_DIR/guest_attestation.py" --parent "$CGROUP_PARENT" --project "$PROJECT" --output "$ARTIFACT_DIR/guest-attestation-before.json" >"$ARTIFACT_DIR/guest-attestation-before.stdout" 2>&1 || true

# Load actor credentials without writing or printing them. Keys are validated;
# values are shell-quoted by Python and the temporary file is removed immediately.
ENV_EXPORTS="$(mktemp)"
chmod 600 "$ENV_EXPORTS"
python3 - "$ACTORS" >"$ENV_EXPORTS" <<'PY'
import json, shlex, sys
allowed={"PERF_USER","PERF_PASSWORD","SEASONAL_MANAGER_WAREHOUSE_USER","SEASONAL_MANAGER_WAREHOUSE_PASSWORD","SEASONAL_MANAGER_MONTHLY_USER","SEASONAL_MANAGER_MONTHLY_PASSWORD","SEASONAL_MANAGER_DETAIL_USER","SEASONAL_MANAGER_DETAIL_PASSWORD","SEASONAL_MANAGER_EXPORT_USER","SEASONAL_MANAGER_EXPORT_PASSWORD"}
data=json.load(open(sys.argv[1], encoding='utf-8'))
missing=sorted(allowed-set(data))
if missing:
    raise SystemExit('actor environment missing keys: '+','.join(missing))
for key in sorted(allowed):
    print(f"{key}={shlex.quote(str(data[key]))}")
PY
set -a
# shellcheck disable=SC1090
. "$ENV_EXPORTS"
set +a
rm -f "$ENV_EXPORTS"

export RUN_ID SEED_MANIFEST_PATH="$MANIFEST" SEASONAL_PROFILE="$SEASONAL_PROFILE_VALUE" SITE_NAME="$SITE_NAME_VALUE"
export REPORT_TO_DATE="2026-11-26" REPORT_FROM_DATE="2026-01-01" EXPORT_FROM_DATE="2025-11-27"
export MEMORY_BUDGET_GB=2 COMPOSE_PROJECT_NAME="$PROJECT" K6_RUNTIME="${K6_RUNTIME:-docker}" STATS_INTERVAL_SECONDS="${STATS_INTERVAL_SECONDS:-2}"

STATS_COLLECTOR_SOURCE="$PERF_ROOT/scripts/stats-collector.sh"
if grep -q $'\r' "$STATS_COLLECTOR_SOURCE"; then
  # TEMPORARY CRLF fallback; see run_bash_script above.
  STATS_COLLECTOR_LF="$PERF_ROOT/scripts/.stats-collector.sh.lf-tmp.$$"
  tr -d '\r' <"$STATS_COLLECTOR_SOURCE" >"$STATS_COLLECTOR_LF"
  chmod +x "$STATS_COLLECTOR_LF"
  TEMP_SCRIPT_PATHS+=("$STATS_COLLECTOR_LF")
  export STATS_COLLECTOR="$STATS_COLLECTOR_LF"
fi

echo "Attesting k6 load-generator placement"
python3 -B "$SCRIPT_DIR/load_generator_attestation.py"   --runtime "$K6_RUNTIME"   --docker-host "${K6_DOCKER_HOST:-}"   --output "$ARTIFACT_DIR/load-generator-attestation.json"   >"$ARTIFACT_DIR/load-generator-attestation.stdout" 2>&1 || true

echo "Validating owner host-environment attestation"
python3 -B "$SCRIPT_DIR/environment_attestation.py"   --attestation "$ENVIRONMENT_ATTESTATION"   --guest-evidence "$ARTIFACT_DIR/guest-attestation-before.json"   --generator-evidence "$ARTIFACT_DIR/load-generator-attestation.json"   --output "$ARTIFACT_DIR/environment-attestation.json"   >"$ARTIFACT_DIR/environment-attestation.stdout" 2>&1 || true

run_oracle_command() {
  local artifact_prefix="$1" command="$2" candidate_csv="${3:-}"
  local status=0
  ORACLE_RUN_ID="$RUN_ID" \
  ORACLE_ARTIFACT_DIR="$ARTIFACT_DIR" \
  ORACLE_APP_COMMIT_SHA="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("app_commit_sha", ""))' "$APP_TREE_METADATA" 2>/dev/null || true)" \
  ORACLE_FIXTURE_SHA256="$FIXTURE_SHA" \
  ORACLE_CANDIDATE_CSV="$candidate_csv" \
  ORACLE_STOCK_CSV="$ARTIFACT_DIR/stock-export.csv" \
  ORACLE_STOCK_CSV_FILTERS="$ARTIFACT_DIR/stock-export-filters.json" \
  bash -c "$command" >"$ARTIFACT_DIR/$artifact_prefix.log" 2>&1 || status=$?
  printf '%s\n' "$status" >"$ARTIFACT_DIR/$artifact_prefix.exit"
  return "$status"
}

if [[ -n "$ORACLE_BEFORE_COMMAND" && "$PREFLIGHT_ONLY" != 1 ]]; then
  echo "Capturing opening stock-oracle evidence"
  if ! run_oracle_command oracle-before-command "$ORACLE_BEFORE_COMMAND"; then
    echo "NO-GO: opening stock-oracle capture failed. See oracle-before-command.log for details." >&2
    exit 4
  fi
fi

if [[ -f "$ARTIFACT_DIR/lease-renew.failed" ]]; then
  echo "INVALID: lease renewal failed before workload; exclusive host/perf use cannot be proven" >&2
  exit 6
fi

K6_SCENARIO="seasonal"
if [[ "$PREFLIGHT_ONLY" == "1" ]]; then
  K6_SCENARIO="seasonal_preflight"
  echo "Running idle preflight: one request of each type before any load"
else
  echo "Running seasonal $SEASONAL_PROFILE_VALUE workload"
fi
if [[ -n "$STEADY_RATE" ]]; then
  python3 -B "$SCRIPT_DIR/guest_resources.py" --parent "$CGROUP_PARENT" \
    >"$ARTIFACT_DIR/guest-resources.jsonl" 2>"$ARTIFACT_DIR/guest-resources.stderr" &
  GUEST_SAMPLER_PID=$!
fi
# Only the explicit series path needs the additional stopped-container evidence.
export QUALIFICATION_SERIES_K6_DIR=""
if [[ "$SERIES_INPUTS_RECORDED" == 1 ]]; then export QUALIFICATION_SERIES_K6_DIR="$ARTIFACT_DIR"; fi
set +e
run_bash_script "$PERF_ROOT/k6/run_k6.sh" "$K6_SCENARIO" | tee "$ARTIFACT_DIR/workload.log"
WORKLOAD_STATUS=${PIPESTATUS[0]}
set -e
stop_guest_sampler

set +e
if [[ "$RUNTIME_PROFILE" == "radical-2gb" ]]; then
  radical_resource_proof "$ARTIFACT_DIR/resource-proof-after.json"
  RESOURCE_PROOF_AFTER_STATUS=$?
else
  python3 -B "$SCRIPT_DIR/resource_proof.py" --runtime-profile "$RUNTIME_PROFILE" --output "$ARTIFACT_DIR/resource-proof-after.json"
  RESOURCE_PROOF_AFTER_STATUS=$?
fi
set -e
printf '%s\n' "$RESOURCE_PROOF_AFTER_STATUS" >"$ARTIFACT_DIR/resource-proof-after.exit"
python3 -B "$SCRIPT_DIR/guest_attestation.py" --parent "$CGROUP_PARENT" --project "$PROJECT" --output "$ARTIFACT_DIR/guest-attestation-after.json" >"$ARTIFACT_DIR/guest-attestation-after.stdout" 2>&1 || true
cp -f "$PERF_ROOT/results/${RUN_ID}-scorecard.md" "$ARTIFACT_DIR/scorecard.md" 2>/dev/null || true
cp -f "$PERF_ROOT/results/${RUN_ID}-seasonal-verification.json" "$ARTIFACT_DIR/seasonal-verification.json" 2>/dev/null || true
cp -f "$PERF_ROOT/results/${RUN_ID}-container-stats.csv" "$ARTIFACT_DIR/container-stats.csv" 2>/dev/null || true
cp -f "$PERF_ROOT/results/${RUN_ID}-k6-summary.json" "$ARTIFACT_DIR/k6-summary.json" 2>/dev/null || true
cp -f "$PERF_ROOT/results/${RUN_ID}-k6.log" "$ARTIFACT_DIR/k6.log" 2>/dev/null || true
rm -rf "$ARTIFACT_DIR/attribution"
cp -a "$PERF_ROOT/results/${RUN_ID}-attribution" "$ARTIFACT_DIR/attribution" 2>/dev/null || true

python3 -B "$SCRIPT_DIR/foreign_load.py" --output "$ARTIFACT_DIR/foreign-load-end.json" >"$ARTIFACT_DIR/foreign-load-end.stdout" 2>&1 || true

MEASURED_EXPORT_CSV=""
if [[ -n "$STEADY_RATE" && "$PREFLIGHT_ONLY" != "1" ]]; then
  if python3 -B "$SCRIPT_DIR/capture_export.py" --docker-dir "$DOCKER_DIR" --site "$SITE_NAME_VALUE" \
    --k6-log "$ARTIFACT_DIR/k6.log" --output "$ARTIFACT_DIR/measured-export.csv" \
    >"$ARTIFACT_DIR/measured-export.log" 2>&1; then
    MEASURED_EXPORT_CSV="$ARTIFACT_DIR/measured-export.csv"
  fi
fi

if [[ -n "$ORACLE_COMMAND" ]]; then
  echo "Running paired stock-oracle evidence command"
  if run_oracle_command oracle-command "$ORACLE_COMMAND" "$MEASURED_EXPORT_CSV" &&
    [[ -n "$MEASURED_EXPORT_CSV" ]]; then
    CSV_COMPARISON_STATUS=0
    python3 -B "$SCRIPT_DIR/csv_export_compare.py" \
      --stock "$ARTIFACT_DIR/stock-export.csv" --candidate "$MEASURED_EXPORT_CSV" \
      --stock-filters "$ARTIFACT_DIR/stock-export-filters.json" \
      --output "$ARTIFACT_DIR/csv-export-verification.json" \
      >"$ARTIFACT_DIR/csv-export-verification.log" 2>&1 || CSV_COMPARISON_STATUS=$?
    printf '%s\n' "$CSV_COMPARISON_STATUS" >"$ARTIFACT_DIR/csv-export-verification.exit"
  fi
fi

if [[ "$RUNTIME_PROFILE" == "radical-2gb" ]]; then
  if [[ -f "$ARTIFACT_DIR/container-stats.csv" && -f "$REPO_ROOT/tools/memory_summary.py" ]]; then
    python3 -B "$REPO_ROOT/tools/memory_summary.py" "$ARTIFACT_DIR/container-stats.csv" --json-out "$ARTIFACT_DIR/memory-summary.json" || true
  fi
  curl -fsS --max-time 5 "http://127.0.0.1:${PERF_EDGE_PORT:-18088}/metrics" >"$ARTIFACT_DIR/edge-metrics-after.json" 2>/dev/null || true
  python3 - "$ARTIFACT_DIR" "$WORKLOAD_STATUS" "$RUN_ID" "$SEASONAL_PROFILE_VALUE" "${STEADY_RATE:-}" "$PREFLIGHT_ONLY" <<'PY_RADICAL_SUMMARY'
import json, pathlib, sys
art = pathlib.Path(sys.argv[1])
workload_exit = int(sys.argv[2])
run_id, profile, steady = sys.argv[3:6]
preflight_only = int(sys.argv[6]) == 1
def load_opt(name):
    p = art / name
    return json.loads(p.read_text(encoding="utf-8")) if p.is_file() else {}
ver = load_opt("seasonal-verification.json")
res = load_opt("resource-proof-after.json")
mem = load_opt("memory-summary.json")
edge = load_opt("edge-metrics-after.json")
verification_ok = True if preflight_only else (ver.get("passed") is True)
passed = (workload_exit == 0) and bool(res.get("passed")) and verification_ok
summary = {
    "run_id": run_id,
    "runtime_profile": "radical-2gb",
    "seasonal_profile": profile,
    "steady_rate": int(steady) if steady else None,
    "workload_exit": workload_exit,
    "verification_passed": ver.get("passed"),
    "resource_proof_passed": res.get("passed"),
    "fleet_memory": mem.get("fleet", {}),
    "edge_metrics": edge,
    "passed": passed,
}
(art / "radical-summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8")
print(json.dumps(summary, indent=2, sort_keys=True))
sys.exit(0 if passed else 1)
PY_RADICAL_SUMMARY
else
  DECISION_ARGS=()
  if [[ "$PREFLIGHT_ONLY" == "1" ]]; then DECISION_ARGS+=(--preflight); fi
  if [[ -n "$STEADY_RATE" ]]; then DECISION_ARGS+=(--steady-rate "$STEADY_RATE"); fi
  if [[ "$ADR0006_LARGE_SALE_AMENDMENT" == 1 ]]; then DECISION_ARGS+=(--adr0006-large-sale-amendment); fi
  python3 -B "$SCRIPT_DIR/qualification_decision.py" \
    --artifact-dir "$ARTIFACT_DIR" \
    --workload-exit "$WORKLOAD_STATUS" \
    --run-id "$RUN_ID" \
    --seasonal-profile "$SEASONAL_PROFILE_VALUE" \
    "${DECISION_ARGS[@]}"
fi
