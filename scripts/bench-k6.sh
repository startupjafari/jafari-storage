#!/usr/bin/env bash
# Load-test a fresh local node with the k6 scenarios in benchmarks/k6.
#
#   scripts/bench-k6.sh [scenario...]       # default: upload download multipart mixed
#
# Environment: DURATION (30s), VUS, SIZE_KB, … (see each script), DURABILITY
# (strict), K6_IMAGE (grafana/k6:1.4.2, used when `k6` is not installed),
# KEEP_DATA=1 to keep the data directory. Results land in
# target/bench-k6/<scenario>.json (k6 end-of-test summary).
set -euo pipefail
source "$HOME/.cargo/env" 2>/dev/null || true
cd "$(dirname "$0")/.."

scenarios=("$@")
[ ${#scenarios[@]} -eq 0 ] && scenarios=(upload download multipart mixed)
port=${PORT:-9300}
access_key=JSBENCHKEY0000000001
secret_key=bench-secret-key-0123456789abcdefghij
out=target/bench-k6
mkdir -p "$out"

cargo build --release -q -p storage-server
data=$(mktemp -d)
cleanup() {
  [ -n "${server:-}" ] && kill "$server" 2>/dev/null && wait "$server" 2>/dev/null || true
  [ "${KEEP_DATA:-0}" = 1 ] || rm -rf "$data"
}
trap cleanup EXIT

JAFARI_SERVER__LISTEN=127.0.0.1:$port \
JAFARI_ADMIN__LISTEN=127.0.0.1:$((port + 1)) \
JAFARI_STORAGE__DATA_DIR="$data" \
JAFARI_STORAGE__DURABILITY=${DURABILITY:-strict} \
JAFARI_STORAGE__MIN_FREE_BYTES=0 \
JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$access_key \
JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$secret_key \
JAFARI_LOGGING__LEVEL=warn \
  ./target/release/jafari-storage serve &
server=$!
for _ in $(seq 50); do
  curl -sf "http://127.0.0.1:$((port + 1))/health/ready" >/dev/null && break
  sleep 0.2
done

run_k6() {
  local script=$1
  shift
  if command -v k6 >/dev/null; then
    k6 run "$@" "benchmarks/k6/$script.js"
  else
    docker run --rm -i --network host -u "$(id -u):$(id -g)" \
      -v "$PWD/benchmarks/k6:/scripts:ro" -v "$PWD/$out:/out" \
      $(env | grep -E '^(DURATION|VUS|SIZE_KB|OBJECTS|PART_MB|PARTS)=' | sed 's/^/-e /') \
      "${K6_IMAGE:-grafana/k6:1.4.2}" run "${@/#$out/\/out}" "/scripts/$script.js"
  fi
}

for scenario in "${scenarios[@]}"; do
  echo "=== $scenario"
  run_k6 "$scenario" \
    -e S3_ENDPOINT="http://127.0.0.1:$port" -e BUCKET="k6-$scenario" \
    --summary-export "$out/$scenario.json" --quiet
done
