#!/bin/zsh
[ "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" = 1 ] || { echo "inspect_tls: not a Tier VM guest; stop" >&2; exit 2; }
# inspect_tls: a network that inspects TLS, inside a Tier VM guest, for
# the real check of the HTTP transport. It makes an authority of its
# own, serves a proxy auto-configuration script, and starts
# `vapor-inspecting-proxy`, which ends TLS with a certificate of that
# authority and records the host, the time, and the byte counts of each
# tunnel. It trusts the authority and sets the script in the network
# settings of the guest, which is why it runs in a guest only: the line
# above ends it anywhere else.
#
#   inspect_tls.sh start     the authority, the script server, the proxy
#   inspect_tls.sh route     the network settings name the script
#   inspect_tls.sh trust     the system trusts the authority
#   inspect_tls.sh report    the tunnels of the record, by host
#
# The authority and its key stay in a folder of the guest's home, never
# in the shared folder, and go away with the guest. The record goes to
# `$R/out/inspect-tls.jsonl`. `vapor-inspecting-proxy` must be next to
# this script: `cargo build -p vapor-vm --bin vapor-inspecting-proxy`.
set -euo pipefail
[ -d "/Volumes/My Shared Files/results" ] || { echo "inspect_tls: no shared folder of a guest; stop" >&2; exit 2; }
R="/Volumes/My Shared Files/results"
HERE="$(cd "$(dirname "$0")" && pwd -P)"
W="$HOME/.inspect-tls"
RECORD="$R/out/inspect-tls.jsonl"
PROXY_PORT=3128
SCRIPT_PORT=8080
SCRIPT_URL="http://127.0.0.1:$SCRIPT_PORT/proxy.pac"

# The first network service that is not disabled.
service() {
  networksetup -listallnetworkservices | sed 1d | grep -v '^\*' | head -1
}

start() {
  [ -x "$HERE/vapor-inspecting-proxy" ] || { echo "inspect_tls: no vapor-inspecting-proxy next to the script" >&2; exit 1; }
  # The processes of an earlier start.
  for pid in "$W/script-server.pid" "$W/proxy.pid"; do
    [ -f "$pid" ] && kill "$(cat "$pid")" 2>/dev/null || true
  done
  rm -rf "$W"
  mkdir -m 700 -p "$W" "$W/script"
  cd "$W"
  cat > ca.cnf <<'EOF'
[req]
distinguished_name = dn
[dn]
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[leaf]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = DNS:*.googleapis.com, DNS:*.googleusercontent.com
authorityKeyIdentifier = keyid
EOF
  openssl ecparam -name prime256v1 -genkey -noout -out authority.key
  openssl req -x509 -new -key authority.key -days 2 -config ca.cnf \
    -extensions authority -subj "/CN=Vapor inspecting test authority" -out authority.pem
  openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
  openssl req -new -key leaf.key -config ca.cnf -subj "/CN=googleapis.com" -out leaf.csr
  openssl x509 -req -in leaf.csr -CA authority.pem -CAkey authority.key -CAcreateserial \
    -days 2 -extfile ca.cnf -extensions leaf -outform DER -out leaf.der
  openssl pkcs8 -topk8 -nocrypt -in leaf.key -outform DER -out leaf.key.der
  rm leaf.csr
  # The script names the proxy for the hosts of Google Drive only, and
  # no route after it, so a request that does not take the proxy fails.
  cat > script/proxy.pac <<EOF
function FindProxyForURL(url, host) {
  if (shExpMatch(host, "*.googleapis.com") || shExpMatch(host, "*.googleusercontent.com"))
    return "PROXY 127.0.0.1:$PROXY_PORT";
  return "DIRECT";
}
EOF
  # The server sees the folder of the script only, never the keys.
  nohup python3 -m http.server "$SCRIPT_PORT" --bind 127.0.0.1 --directory "$W/script" \
    > "$W/script-server.log" 2>&1 &
  echo $! > "$W/script-server.pid"
  mkdir -p "$R/out"
  nohup "$HERE/vapor-inspecting-proxy" --listen "127.0.0.1:$PROXY_PORT" \
    --certificate "$W/leaf.der" --key "$W/leaf.key.der" --record "$RECORD" \
    > "$W/proxy.log" 2>&1 &
  echo $! > "$W/proxy.pid"
  # The server can take some seconds to start.
  curl -fsS --retry 10 --retry-connrefused --retry-delay 1 "$SCRIPT_URL" > /dev/null
  kill -0 "$(cat "$W/proxy.pid")"
  echo "inspect_tls: the authority is made, the script is served at $SCRIPT_URL, and the proxy listens on 127.0.0.1:$PROXY_PORT"
}

route() {
  sudo -n networksetup -setautoproxyurl "$(service)" "$SCRIPT_URL"
  sudo -n networksetup -setautoproxystate "$(service)" on
  networksetup -getautoproxyurl "$(service)"
}

trust() {
  sudo -n security add-trusted-cert -d -r trustRoot \
    -k /Library/Keychains/System.keychain "$W/authority.pem"
  echo "inspect_tls: the system trusts the authority"
}

report() {
  python3 - "$RECORD" <<'EOF'
import json, sys
hosts = {}
for line in open(sys.argv[1]):
    tunnel = json.loads(line)
    entry = hosts.setdefault(tunnel["host"], {"tunnels": 0, "up": 0, "down": 0, "ends": {}})
    entry["tunnels"] += 1
    entry["up"] += tunnel["up"]
    entry["down"] += tunnel["down"]
    entry["ends"][tunnel["end"]] = entry["ends"].get(tunnel["end"], 0) + 1
for host, entry in sorted(hosts.items()):
    ends = ", ".join(f"{count} {end}" for end, count in sorted(entry["ends"].items()))
    print(f"{host}: {entry['tunnels']} tunnels, {entry['up']} bytes up, {entry['down']} bytes down ({ends})")
EOF
}

case "${1-}" in
  start) start ;;
  route) route ;;
  trust) trust ;;
  report) report ;;
  *) sed -n '12,15p' "$0" >&2; exit 2 ;;
esac
