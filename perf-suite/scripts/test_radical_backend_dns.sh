#!/usr/bin/env bash
set -euo pipefail

IMAGE=${RADICAL_DNS_NGINX_IMAGE:-frappe/erpnext@sha256:3847babae025dae001e638b7fc5503c944fd968216b3074e60edfcc240fb2db6}
PYTHON_IMAGE=${RADICAL_DNS_PYTHON_IMAGE:-python:3.12-slim}
DOCKER_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../docker" && pwd)

workdir=$(mktemp -d "/tmp/radns-fixture.XXXXXX")
net_id=""
echo_a_id=""
echo_b_id=""
ingress_id=""

cleanup() {
	for cid in "$echo_a_id" "$echo_b_id" "$ingress_id"; do
		if [[ -n $cid ]]; then
			docker rm -f "$cid" >/dev/null 2>&1 || true
		fi
	done
	if [[ -n $net_id ]]; then
		docker network rm "$net_id" >/dev/null 2>&1 || true
	fi
	rm -rf "$workdir"
}
trap cleanup EXIT

cat >"$workdir/echo_server.py" <<'EOF'
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit

count = 0


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _answer(self):
        global count
        length = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(length).decode() if length else ""
        count += 1
        parts = urlsplit(self.path)
        payload = json.dumps({
            "marker": os.environ["MARKER"],
            "method": self.command,
            "path": parts.path,
            "query": parts.query,
            "body": body,
            "count": count,
        }).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    do_GET = _answer
    do_POST = _answer

    def log_message(self, *args):
        pass


HTTPServer(("0.0.0.0", 8000), Handler).serve_forever()
EOF

cat >"$workdir/probe.py" <<'EOF'
import json
import sys
import urllib.request

method, path = sys.argv[1], sys.argv[2]
body = sys.argv[3].encode() if len(sys.argv) > 3 else None
req = urllib.request.Request("http://frontend:8080" + path, data=body, method=method)
try:
    with urllib.request.urlopen(req, timeout=10) as resp:
        print(resp.read().decode())
except urllib.error.HTTPError as exc:
    print(json.dumps({"marker": "http-error", "status": exc.code}))
except Exception as exc:
    print(json.dumps({"marker": "conn-error", "detail": type(exc).__name__}))
EOF

probe() {
	docker run --rm --network "$net_id" -v "$workdir/probe.py:/probe.py:ro" \
		"$PYTHON_IMAGE" python /probe.py "$@"
}

require() {
	local desc=$1 actual=$2 expected=$3
	if [[ $actual != "$expected" ]]; then
		echo "FAIL: $desc: expected [$expected] got [$actual]" >&2
		exit 1
	fi
	echo "ok: $desc"
}

field() {
	python3 -c "import json,sys; print(json.loads(sys.argv[1])[sys.argv[2]])" "$1" "$2"
}

net_id=$(docker network create --internal "radns-net-$(openssl rand -hex 4)")

echo_a_id=$(docker run -d --network "$net_id" --network-alias backend \
	-e MARKER=alpha -v "$workdir/echo_server.py:/echo_server.py:ro" \
	"$PYTHON_IMAGE" python /echo_server.py)

ingress_id=$(docker run -d --network "$net_id" --network-alias frontend \
	-e BACKEND=backend:8000 -e SOCKETIO=websocket:9000 -e NGINX_LISTEN_PORT=8080 \
	-e FRAPPE_SITE_NAME_HEADER=radns.localhost -e PROXY_READ_TIMEOUT=120 \
	-e CLIENT_MAX_BODY_SIZE=50m \
	-v "$DOCKER_DIR/nginx-guest.conf:/etc/nginx/nginx.conf:ro" \
	-v "$DOCKER_DIR/nginx-radical.conf.template:/templates/nginx/frappe.conf.template:ro" \
	"$IMAGE" nginx-entrypoint.sh)

deadline=$((SECONDS + 30))
until [[ $(field "$(probe GET /dns-probe?ready=1)" marker 2>/dev/null) == alpha ]] || ((SECONDS >= deadline)); do
	sleep 1
done

response=$(probe GET "/dns-probe-path?x=1&y=two")
require "phase A GET marker" "$(field "$response" marker)" "alpha"
require "phase A GET path preserved" "$(field "$response" path)" "/dns-probe-path"
require "phase A GET query preserved" "$(field "$response" query)" "x=1&y=two"

response=$(probe POST "/api/method/login" "sample=before")
require "phase A POST marker" "$(field "$response" marker)" "alpha"
require "phase A POST path preserved" "$(field "$response" path)" "/api/method/login"
require "phase A POST body preserved" "$(field "$response" body)" "sample=before"

ip_a=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$echo_a_id")

echo_b_id=$(docker run -d --network "$net_id" --network-alias backend \
	-e MARKER=beta -v "$workdir/echo_server.py:/echo_server.py:ro" \
	"$PYTHON_IMAGE" python /echo_server.py)
ip_b=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$echo_b_id")

docker rm -f "$echo_a_id" >/dev/null
echo_a_id=""

require "old backend IP nonempty" "$([[ -n $ip_a ]] && echo yes)" "yes"
require "new backend IP nonempty" "$([[ -n $ip_b ]] && echo yes)" "yes"
if [[ $ip_a == "$ip_b" ]]; then
	echo "FAIL: backend IPs not distinct: $ip_a" >&2
	exit 1
fi
echo "ok: backend IPs distinct: old=$ip_a new=$ip_b"

swapped=""
deadline=$((SECONDS + 45))
while ((SECONDS < deadline)); do
	if [[ $(field "$(probe GET /dns-probe?swap=1)" marker 2>/dev/null) == beta ]]; then
		swapped=1
		break
	fi
	sleep 2
done
require "backend swap observed within TTL window without ingress reload" "$swapped" "1"

last_count=""
for round in 1 2 3 4 5; do
	response=$(probe GET "/dns-probe-after?round=$round")
	require "phase B GET marker round $round" "$(field "$response" marker)" "beta"
	require "phase B GET query preserved round $round" "$(field "$response" query)" "round=$round"
	last_count=$(field "$response" count)
done

response=$(probe POST "/api/method/login" "sample=after")
require "phase B POST marker" "$(field "$response" marker)" "beta"
require "phase B POST body preserved" "$(field "$response" body)" "sample=after"
require "phase B POST exactly one upstream attempt" "$(field "$response" count)" "$((last_count + 1))"

require "nginx never restarted" \
	"$(docker inspect -f '{{.RestartCount}}' "$ingress_id")" "0"

echo "PASS: radical backend DNS swap delivered on pinned nginx without reload (old=$ip_a new=$ip_b)"
