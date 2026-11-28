#!/usr/bin/env bash
# A throw-away Jafari Storage node for the SDK end-to-end tests.
#
#   eval "$(sdks/e2e-server.sh start)"   # exports JAFARI_* for the tests
#   sdks/e2e-server.sh stop
#
# E2E_SERVER_BIN=path/to/jafari-storage skips the release build (not a JAFARI_*
# name: those configure the server); PORT changes
# the port (default 9400; the admin listener takes PORT + 1).
set -euo pipefail
source "$HOME/.cargo/env" 2>/dev/null || true
cd "$(dirname "$0")/.."
state=${TMPDIR:-/tmp}/jafari-sdk-e2e
port=${PORT:-9400}
case "${1:-}" in
  start)
    # E2E_SERVER_BIN runs an already built server instead of building one.
    bin=${E2E_SERVER_BIN:-${CARGO_TARGET_DIR:-./target}/release/jafari-storage}
    if [ -z "${E2E_SERVER_BIN:-}" ]; then
      cargo build --release -q -p storage-server >&2
    fi
    rm -rf "$state" && mkdir -p "$state"
    JAFARI_SERVER__LISTEN=0.0.0.0:$port \
    JAFARI_ADMIN__LISTEN=127.0.0.1:$((port + 1)) \
    JAFARI_STORAGE__DATA_DIR="$state/data" \
    JAFARI_STORAGE__MIN_FREE_BYTES=0 \
    JAFARI_GOVERNOR__ADAPTIVE__ENABLED=false \
    JAFARI_MAINTENANCE__OUTBOX_POLL_INTERVAL_MS=100 \
    JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=JSSDKE2EKEY000000001 \
    JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=sdk-e2e-secret-0123456789abcdefghijkl \
    JAFARI_LOGGING__LEVEL=warn \
      nohup "$bin" serve >"$state/server.log" 2>&1 &
    echo $! >"$state/pid"
    for _ in $(seq 50); do
      curl -sf "http://127.0.0.1:$((port + 1))/health/ready" >/dev/null && break
      sleep 0.2
    done
    echo "export JAFARI_ENDPOINT=http://127.0.0.1:$port"
    echo "export JAFARI_ACCESS_KEY=JSSDKE2EKEY000000001"
    echo "export JAFARI_SECRET_KEY=sdk-e2e-secret-0123456789abcdefghijkl"
    ;;
  stop)
    [ -f "$state/pid" ] && kill "$(cat "$state/pid")" 2>/dev/null || true
    rm -rf "$state"
    ;;
  *)
    echo "usage: $0 start|stop" >&2
    exit 2
    ;;
esac
