#!/usr/bin/env bash
# INV-15 (image side): a box image trusts the runtime CA once it is present at
# /.msb/tls/ca.pem, and only then.
#
# Usage: images/check-ca-trust.sh <image-ref>
#
# Simulates the runtime's TLS interception without KVM: a throwaway test CA is
# mounted at /.msb/tls/ca.pem and an HTTPS server on the host presents a
# certificate signed by it. The real runtime is covered by the `runtime-ca`
# job of .github/workflows/images.yml.
#
# Asserts:
#   1. with the CA: curl and git (system trust store) succeed, running as `agent`
#   2. with the CA: node succeeds too, if the image has node (NODE_EXTRA_CA_CERTS)
#   3. without the CA: curl fails with a certificate error (negative control)
#   4. started unprivileged with an untrusted CA: the entrypoint refuses
# And of the entrypoint's other job (INV-60, ADR-0014):
#   5. the image holds the process recorder, and nothing starts when it cannot record
# And of the user the entrypoint drops to, if the image has Claude Code:
#   6. `agent` can read Claude Code's managed settings and cannot change them
# Needs: docker, openssl, python3 on the host.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <image-ref>" >&2
    exit 2
fi
image="$1"
host=microbox-ca-test.internal
port="${MICROBOX_CA_TEST_PORT:-18443}"
url="https://$host:$port/"

work="$(mktemp -d)"
server_pid=""
cleanup() {
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

# Throwaway test CA and server certificate; nothing here is a secret.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 \
    -subj "/CN=microbox test runtime CA" \
    -keyout "$work/ca.key" -out "$work/ca.pem" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -subj "/CN=$host" -keyout "$work/srv.key" -out "$work/srv.csr" 2>/dev/null
printf 'subjectAltName=DNS:%s\nextendedKeyUsage=serverAuth\n' "$host" > "$work/ext"
openssl x509 -req -in "$work/srv.csr" -CA "$work/ca.pem" -CAkey "$work/ca.key" \
    -CAcreateserial -days 1 -extfile "$work/ext" -out "$work/srv.pem" 2>/dev/null
chmod 0644 "$work/ca.pem"

mkdir "$work/www" && echo "microbox-ca-ok" > "$work/www/index.html"
python3 -I - "$work" "$port" <<'PY' &
import http.server, ssl, sys, functools
work, port = sys.argv[1], int(sys.argv[2])
class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass
class Server(http.server.ThreadingHTTPServer):
    def handle_error(self, request, client_address):
        pass  # rejected handshakes are expected (negative controls)
handler = functools.partial(Quiet, directory=f"{work}/www")
httpd = Server(("127.0.0.1", port), handler)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(f"{work}/srv.pem", f"{work}/srv.key")
httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
httpd.serve_forever()
PY
server_pid=$!
for _ in $(seq 1 50); do
    curl -s -o /dev/null --cacert "$work/ca.pem" --resolve "$host:$port:127.0.0.1" "$url" && break
    sleep 0.1
done

run() {
    docker run --rm --network host --add-host "$host:127.0.0.1" "$@"
}

fail=0
check() {
    local name="$1" expect="$2"; shift 2
    local out rc=0
    out="$("$@" 2>&1)" || rc=$?
    # expect: "ok" (exit 0) or the exact exit code of the expected refusal, so a
    # docker or network error never counts as a passing negative control.
    if { [ "$expect" = ok ] && [ "$rc" -eq 0 ]; } || [ "$expect" = "$rc" ]; then
        echo "PASS  $name"
    else
        echo "FAIL  $name (exit $rc, expected $expect)"
        printf '%s\n' "$out" | tail -n 5 | sed 's/^/      /'
        fail=1
    fi
}

ca=(-v "$work/ca.pem:/.msb/tls/ca.pem:ro")

check "with CA: runs as agent" ok \
    run "${ca[@]}" "$image" sh -c 'test "$(id -un)" = agent'
check "with CA: curl trusts the runtime CA" ok \
    run "${ca[@]}" "$image" curl -fsS "$url"
check "with CA: git trusts the runtime CA" ok \
    run "${ca[@]}" "$image" sh -c "git ls-remote '$url' 2>&1 | grep -q 'not found'"
check "without CA: git rejects the certificate" ok \
    run "$image" sh -c "git ls-remote '$url' 2>&1 | grep -q -i 'certificate'"
if docker run --rm --entrypoint sh "$image" -c 'command -v node' >/dev/null 2>&1; then
    check "with CA: node trusts the runtime CA" ok \
        run "${ca[@]}" "$image" node -e "require('https').get('$url', r => process.exit(r.statusCode === 200 ? 0 : 1)).on('error', e => { console.error(e.message); process.exit(1); })"
fi
# curl exit 60: peer certificate cannot be authenticated with known CA certificates.
check "without CA: curl rejects the certificate" 60 \
    run "$image" curl -fsS "$url"
unprivileged_refused() {
    local out
    out="$(run --user agent "${ca[@]}" "$image" true 2>&1)" && return 1
    printf '%s\n' "$out" | grep -q 'runtime CA present but not trusted'
}
check "unprivileged start with untrusted CA is refused" ok unprivileged_refused


# INV-60 (image side): the image holds the process recorder, and a command that is to be
# recorded does not start without one. There is no box here, so recording has to fail.
not_recorded() {
    local out rc=0
    out="$(run "$image" --record-processes 8443 echo started 2>&1)" || rc=$?
    [ "$rc" -eq 125 ] && printf '%s\n' "$out" | grep -q '^microbox-recorder: ' \
        && ! printf '%s\n' "$out" | grep -q started
}
check "a command that cannot be recorded does not start" ok not_recorded
check "the recorder is root's only" ok \
    run --entrypoint sh "$image" -c 'test "$(stat -c "%u %a" /usr/local/bin/microbox-recorder)" = "0 700"'

# Claude Code ignores managed settings it cannot read, and then denies itself every edit.
if docker run --rm --entrypoint sh "$image" -c 'command -v claude' >/dev/null 2>&1; then
    check "the agent can read Claude Code's managed settings" ok \
        run "$image" grep -q '"defaultMode": "bypassPermissions"' /etc/claude-code/managed-settings.json
    # All of it belongs to root (an owner could change the mode) and none of it is writable for
    # the agent, nor is /etc, where the folder could be replaced.
    # shellcheck disable=SC2016 # expanded in the container
    check "the agent cannot change Claude Code's managed settings" ok \
        run "$image" sh -c 'test "$(id -un)" = agent &&
            etc="$(find /etc -maxdepth 0 \( ! -user root -o -writable \))" &&
            settings="$(find -L /etc/claude-code \( ! -user root -o -writable \))" &&
            echo "not only root can change: $etc $settings" && test -z "$etc$settings"'
fi

exit "$fail"
