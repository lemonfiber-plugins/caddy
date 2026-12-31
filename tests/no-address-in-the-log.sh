#!/usr/bin/env bash
# No address somebody asks for stands in Caddy's log, nor in any file its container keeps: on the image plugin.toml pins, with the
# configuration it starts from, while the service behind a name is gone, answers and hangs up
# half-way, asked by its name and on a port by no name. Once as it is, and once with every
# request logged and at debug level. Without what keeps addresses out, the same check finds one.
set -euo pipefail
cd "$(dirname "$0")/.."

image="$(sed -n 's/^image *= *"\(.*\)"/\1/p' plugin.toml | head -1)"
image="$image@$(sed -n 's/^digest *= *"\(.*\)"/\1/p' plugin.toml | head -1)"
name=requests.home.local
network=caddy-log-check
work="$(mktemp -d)"
chmod 755 "$work"
trap 'docker rm -f caddy-check seerr >/dev/null 2>&1; docker network rm "$network" >/dev/null 2>&1' EXIT
docker network create "$network" >/dev/null

service() {
  local program="$1"
  docker rm -f seerr >/dev/null 2>&1 || true
  [[ -n "$program" ]] || return 0
  docker run -d --name seerr --network "$network" docker.io/library/python:3.13-alpine \
    python3 -u -c "$program" >/dev/null
  for _ in $(seq 1 30); do
    docker exec seerr python3 -c 'import socket; socket.create_connection(("127.0.0.1", 5055), 1)' 2>/dev/null && return 0
    sleep 1
  done
  echo "::error::the service behind the name did not start"
  exit 1
}

answers='
import http.server
class Answer(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(302)
        self.send_header("Location", self.path)
        self.send_header("Content-Length", "0")
        self.end_headers()
    do_POST = do_GET
http.server.HTTPServer(("", 5055), Answer).serve_forever()'
hangs_up='
import socket
listening = socket.create_server(("", 5055))
while True:
    asked, _ = listening.accept()
    asked.recv(10)
    asked.close()'

asked() {
  local secret="$1" expected="$2" status
  local at="https://$name:18443/invitation/$secret"
  for more in "" "?key=$secret"; do
    status="$(curl -sk -m 20 -o /dev/null -w '%{http_code}' -e "$at" \
      --resolve "$name:18443:127.0.0.1" "$at$more")"
    [[ "$status" = "$expected" ]] || { echo "::error::$secret answered $status, not $expected"; exit 1; }
  done
  curl -sk -m 20 -o /dev/null -d "secret=$secret" --resolve "$name:18443:127.0.0.1" "$at"
  curl -s -m 20 -o /dev/null -H "Host: $name" "http://127.0.0.1:18080/invitation/$secret"
  curl -s -m 20 -o /dev/null -H "Host: nobody.home.local" "http://127.0.0.1:18080/invitation/$secret"
  status="$(curl -s -m 20 -o /dev/null -w '%{http_code}' "http://127.0.0.1:18090/invitation/$secret")"
  [[ "$status" = "$expected" ]] || { echo "::error::$secret answered $status on its port, not $expected"; exit 1; }
  sleep 1
}

stands() {
  local secret="$1"
  [[ "$({ docker logs caddy-check 2>&1; docker export caddy-check; } | grep -acF "$secret")" -gt 0 ]]
}

kept_out() {
  local secret="$1" expected="$2"
  asked "$secret" "$expected"
  if stands "$secret"; then
    echo "::error::an address stands in Caddy's log"
    exit 1
  fi
}

starts() {
  docker rm -f caddy-check >/dev/null 2>&1 || true
  docker run -d --name caddy-check --network "$network" \
    -p 127.0.0.1:18443:8443 -p 127.0.0.1:18080:8080 -p 127.0.0.1:18090:8090 \
    -v "$work/caddy.json:/etc/caddy/caddy.json:ro" --entrypoint caddy "$image" \
    run --config /etc/caddy/caddy.json >/dev/null
  for _ in $(seq 1 30); do
    [[ "$(curl -s -m 2 -o /dev/null -w '%{http_code}' -H "Host: $name" http://127.0.0.1:18080/)" = 308 ]] && return 0
    sleep 1
  done
  echo "::error::Caddy did not start"
  exit 1
}

jq '.apps.http.servers["lemonfiber-lan-8090"] = {
  "listen": [":8090"], "automatic_https": {"disable": true},
  "routes": [{"handle": [{"handler": "reverse_proxy", "upstreams": [{"dial": "seerr:5055"}]}], "terminal": true}]
}' config/caddy/caddy.json > "$work/ported.json"

for log in plain everything; do
  if [[ "$log" = plain ]]; then
    cp "$work/ported.json" "$work/caddy.json"
  else
    jq '.logging.logs.default.level = "DEBUG" | .apps.http.servers[].logs = {}' \
      "$work/ported.json" > "$work/caddy.json"
  fi
  chmod 644 "$work/caddy.json"
  service ""
  starts
  kept_out "gone-$log-4f9a1c" 502
  service "$answers"
  kept_out "answered-$log-4f9a1c" 302
  service "$hangs_up"
  kept_out "hung-up-$log-4f9a1c" 502
  lines="$(docker logs caddy-check 2>&1 | grep -c '"status":502' || true)"
  [[ "$lines" -ge 6 ]] || { echo "::error::Caddy logged $lines failures, so this proves nothing"; exit 1; }
  echo "$log: no address in $(docker logs caddy-check 2>&1 | wc -l) lines, $lines of them failures"
done

jq 'del(.logging)' "$work/ported.json" > "$work/caddy.json"
service ""
starts
asked "unkept-4f9a1c" 502
stands "unkept-4f9a1c" || { echo "::error::this check finds no address where Caddy writes one"; exit 1; }
echo "without what keeps addresses out: found"
