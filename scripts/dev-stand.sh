#!/usr/bin/env bash
# Local demo stand: a primary Jafari Storage node, a second node used as the
# Portable Objects backend "archive", and a mock OpenID Connect provider for
# console SSO and STS. Optionally a three-node cluster on PostgreSQL.
#
# Everything runs on 127.0.0.1 with fixed, public development credentials.
# Never expose these ports or reuse these secrets anywhere else.
#
# Seed it with demo data afterwards: scripts/dev-seed.sh
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/dev-stand.sh <command>

Commands:
  start           build (unless SKIP_BUILD=1), start the mock OIDC provider,
                  the archive node and the primary node, wait until ready
  stop            stop everything this script started (nodes, cluster, OIDC mock)
  restart         stop, then start
  status          show what runs, URLs and credentials
  reset           stop and delete .dev-stand/ (all stand data)
  logs [name]     tail a log (primary, archive, oidc, c1, c2, c3; default primary)
  config [name]   print a node's effective configuration (secrets redacted)
  cli NAME ARGS   run a CLI command against a node's data and settings, e.g.
                  cli primary verify | cli primary usage | cli primary audit
  cluster-start   start a 3-node cluster on PostgreSQL (container jafari-pg)
  cluster-stop    stop the cluster nodes (jafari-pg keeps running)
  help            this text

Environment:
  JAFARI_STAND_ROOT  checkout whose .dev-stand/ (data, logs, pids), console/dist
                     and target/ the stand uses (default: this script's repository)
  CARGO_TARGET_DIR   cargo target directory (default: $JAFARI_STAND_ROOT/target)
  SKIP_BUILD=1       do not run cargo / npm; use the existing binary and console
  DEV_STAND_OIDC=0   do not start the mock OIDC provider (no SSO, no STS)

Endpoints (start):
  primary  S3/JTP http://127.0.0.1:9000   console http://127.0.0.1:9001/console/
  archive  S3     http://127.0.0.1:9300   console http://127.0.0.1:9301/console/
  OIDC     http://127.0.0.1:8090/jafari   (ghcr.io/navikt/mock-oauth2-server)
Cluster (cluster-start): S3 9400/9410/9420, consoles 9401/9411/9421.

A token for STS AssumeRoleWithWebIdentity from the mock provider:
  TOKEN=$(curl -s http://127.0.0.1:8090/jafari/token -d grant_type=client_credentials \
    -d client_id=ci -d client_secret=ci -d scope=jafari-sts | jq -r .access_token)
  curl -s "http://127.0.0.1:9000/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15\
&RoleArn=media-editor&RoleSessionName=demo&WebIdentityToken=$TOKEN"
EOF
}

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SOURCE_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)
STAND_ROOT=$(cd "${JAFARI_STAND_ROOT:-$SOURCE_ROOT}" && pwd)
STAND_DIR="$STAND_ROOT/.dev-stand"
TARGET_DIR="${CARGO_TARGET_DIR:-$STAND_ROOT/target}"
BIN="$TARGET_DIR/release/jafari-storage"
# The stand root's profile when it has one: running nodes then depend on no file
# of a worktree that may go away.
CONFIG="$STAND_ROOT/config/development.toml"
[[ -f "$CONFIG" ]] || CONFIG="$SOURCE_ROOT/config/development.toml"
CONSOLE_DIST="$STAND_ROOT/console/dist"

# ---- fixed development credentials (local only) --------------------------------
ADMIN_TOKEN="dev-admin-token-change-me"
ADMIN_USER="admin"
ADMIN_PASSWORD="jafari-admin-2026"
PRIMARY_ROOT_KEY="JSDEVROOT00000000001"
PRIMARY_ROOT_SECRET="devstand-primary-root-secret-2026-000001"
ARCHIVE_ROOT_KEY="JSDEVARCHIVE00000001"
ARCHIVE_ROOT_SECRET="devstand-archive-root-secret-2026-000001"
CLUSTER_ROOT_KEY="JSDEVCLUSTER00000001"
CLUSTER_ROOT_SECRET="devstand-cluster-root-secret-2026-000001"
CLUSTER_SECRET="devstand-cluster-secret-0123456789abcdef"
# 32 bytes, base64: every cluster node must share the master key.
CLUSTER_MASTER_KEY="mNkgblicmNhLXH2E2xYGYseEykBsioQ7astPekdpeWA="

OIDC_IMAGE="ghcr.io/navikt/mock-oauth2-server:2.2.1"
OIDC_CONTAINER="jafari-dev-oidc"
OIDC_PORT=8090
OIDC_ISSUER="http://127.0.0.1:$OIDC_PORT/jafari"

PG_CONTAINER="jafari-pg"
PG_DB="jafari_devstand"
PG_URL="postgres://postgres:jafari@127.0.0.1:15432/$PG_DB"

log() { printf '\033[1;34m[stand]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[stand]\033[0m %s\n' "$*" >&2; }
die() {
  printf '\033[1;31m[stand]\033[0m %s\n' "$*" >&2
  exit 1
}

# ---- build ---------------------------------------------------------------------

build() {
  if [[ "${SKIP_BUILD:-0}" == 1 ]]; then
    [[ -x "$BIN" ]] || die "SKIP_BUILD=1 but $BIN does not exist"
    return
  fi
  command -v cargo >/dev/null || export PATH="$HOME/.cargo/bin:$PATH"
  log "building the server (release) into $TARGET_DIR"
  (cd "$SOURCE_ROOT" && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --locked -p storage-server)
  log "building the console in $STAND_ROOT/console"
  (cd "$STAND_ROOT/console" && npm ci --no-audit --no-fund --loglevel=error && npm run build)
}

# ---- process helpers -----------------------------------------------------------

pid_file() { echo "$STAND_DIR/$1.pid"; }

running() {
  local pid_path pid
  pid_path=$(pid_file "$1")
  [[ -f "$pid_path" ]] || return 1
  pid=$(<"$pid_path")
  kill -0 "$pid" 2>/dev/null
}

port_busy() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

# start_node NAME ENV... : runs the server detached with the given variables.
start_node() {
  local name=$1
  shift
  if running "$name"; then
    log "$name already runs (pid $(<"$(pid_file "$name")"))"
    return
  fi
  mkdir -p "$STAND_DIR/$name"
  log "starting $name"
  (
    cd "$STAND_ROOT"
    run_server "$@" -- serve </dev/null >>"$STAND_DIR/$name.log" 2>&1 &
    echo $! >"$(pid_file "$name")"
  )
}

stop_node() {
  local name=$1 pid_path pid
  pid_path=$(pid_file "$name")
  [[ -f "$pid_path" ]] || return 0
  pid=$(<"$pid_path")
  if kill -0 "$pid" 2>/dev/null; then
    log "stopping $name (pid $pid)"
    kill "$pid"
    for _ in $(seq 1 40); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.5
    done
    kill -0 "$pid" 2>/dev/null && kill -9 "$pid"
  fi
  rm -f "$pid_path"
}

wait_ready() {
  local name=$1 url=$2
  for _ in $(seq 1 120); do
    if curl -fsS -o /dev/null "$url/health/ready" 2>/dev/null; then
      log "$name is ready ($url)"
      return
    fi
    running "$name" || {
      tail -n 30 "$STAND_DIR/$name.log" >&2
      die "$name exited; see $STAND_DIR/$name.log"
    }
    sleep 0.5
  done
  die "$name is not ready after 60 s; see $STAND_DIR/$name.log"
}

# Settings shared by every node of the stand.
common_env() {
  echo "JAFARI_ADMIN__TOKEN=$ADMIN_TOKEN"
  echo "JAFARI_ADMIN__CONSOLE_DIR=$CONSOLE_DIST"
  echo "JAFARI_BOOTSTRAP__ADMIN_USERNAME=$ADMIN_USER"
  echo "JAFARI_BOOTSTRAP__ADMIN_PASSWORD=$ADMIN_PASSWORD"
  echo "JAFARI_LOGGING__LEVEL=info,sqlx=warn,hyper=info,jafari::access=warn"
  echo "JAFARI_SEARCH__ENABLED=true"
  echo "JAFARI_SEARCH__EMBEDDER=hashing"
}

primary_env() {
  common_env
  echo "JAFARI_SERVER__LISTEN=127.0.0.1:9000"
  echo "JAFARI_ADMIN__LISTEN=127.0.0.1:9001"
  echo "JAFARI_STORAGE__DATA_DIR=$STAND_DIR/primary"
  echo "JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$PRIMARY_ROOT_KEY"
  echo "JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$PRIMARY_ROOT_SECRET"
  echo "JAFARI_CLUSTER__NODE_ID=primary"
  echo "JAFARI_CLUSTER__JURISDICTION=local"
  # Envelope encryption with KEKs sealed by the node's master key.
  echo "JAFARI_ENCRYPTION__ENABLED=true"
  echo "JAFARI_ENCRYPTION__PROVIDER=local"
  # GLACIER: instant reads, data on the archive node. DEEP_ARCHIVE: also on
  # the archive node, but readable only after RestoreObject.
  # (A dict value keeps the class names upper case; JAFARI_STORAGE_CLASSES__GLACIER
  # would add a lower-case key next to the default one.)
  echo 'JAFARI_STORAGE_CLASSES={GLACIER="archive",DEEP_ARCHIVE="archive"}'
  echo 'JAFARI_RESTORE__REQUIRED_CLASSES=["DEEP_ARCHIVE"]'
  echo "JAFARI_RESTORE__INTERVAL_SECS=15"
  # Short background intervals so the demo moves quickly.
  echo "JAFARI_MAINTENANCE__GC_INTERVAL_SECS=30"
  echo "JAFARI_MAINTENANCE__LIFECYCLE_INTERVAL_SECS=300"
  echo "JAFARI_MAINTENANCE__SCRUB_INTERVAL_HOURS=1"
  echo "JAFARI_MAINTENANCE__MULTIPART_EXPIRY_HOURS=72"
  echo "JAFARI_PORTABLE__TIERING_INTERVAL_SECS=10"
  echo "JAFARI_PORTABLE__MIGRATION_INTERVAL_SECS=5"
  echo "JAFARI_CACHE__L2_BYTES=1073741824"
  if oidc_wanted; then
    echo "JAFARI_ADMIN__OIDC__ENABLED=true"
    echo "JAFARI_ADMIN__OIDC__DISPLAY_NAME=Mock SSO (dev)"
    echo "JAFARI_ADMIN__OIDC__ISSUER=$OIDC_ISSUER"
    echo "JAFARI_ADMIN__OIDC__CLIENT_ID=jafari-console"
    echo "JAFARI_ADMIN__OIDC__CLIENT_SECRET=dev-oidc-client-secret"
    echo "JAFARI_ADMIN__OIDC__REDIRECT_URL=http://127.0.0.1:9001/admin/v1/auth/oidc/callback"
    echo 'JAFARI_ADMIN__OIDC__GROUP_ROLES={jafari-admins=["admin"],jafari-operators=["operator"],jafari-auditors=["auditor"]}'
    echo "JAFARI_STS__ENABLED=true"
    echo "JAFARI_STS__ISSUER=$OIDC_ISSUER"
    echo 'JAFARI_STS__AUDIENCES=["jafari-sts"]'
    echo 'JAFARI_STS__GROUP_ROLES={jafari-ci=["read-only","media-editor"]}'
    echo "JAFARI_STS__USE_BINDINGS=true"
  fi
}

archive_env() {
  common_env
  echo "JAFARI_SERVER__LISTEN=127.0.0.1:9300"
  echo "JAFARI_ADMIN__LISTEN=127.0.0.1:9301"
  echo "JAFARI_STORAGE__DATA_DIR=$STAND_DIR/archive"
  echo "JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$ARCHIVE_ROOT_KEY"
  echo "JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$ARCHIVE_ROOT_SECRET"
  echo "JAFARI_CLUSTER__NODE_ID=archive"
  echo "JAFARI_CLUSTER__JURISDICTION=eu-archive"
  echo "JAFARI_MEDIA__ENABLED=false"
  echo "JAFARI_SEARCH__REINDEX_ON_START=false"
}

# cluster_env INDEX (0-2)
cluster_env() {
  local i=$1 zones=(a b c) base
  base=$((9400 + i * 10))
  common_env
  echo "JAFARI_SERVER__LISTEN=127.0.0.1:$base"
  echo "JAFARI_ADMIN__LISTEN=127.0.0.1:$((base + 1))"
  echo "JAFARI_STORAGE__DATA_DIR=$STAND_DIR/c$((i + 1))"
  echo "JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$CLUSTER_ROOT_KEY"
  echo "JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$CLUSTER_ROOT_SECRET"
  echo "JAFARI_SECURITY__MASTER_KEY=$CLUSTER_MASTER_KEY"
  echo "JAFARI_METADATA__BACKEND=postgres"
  echo "JAFARI_METADATA__POSTGRES_URL=$PG_URL"
  echo "JAFARI_CLUSTER__ENABLED=true"
  echo "JAFARI_CLUSTER__NODE_ID=c$((i + 1))"
  echo "JAFARI_CLUSTER__ZONE=${zones[$i]}"
  echo "JAFARI_CLUSTER__LISTEN=127.0.0.1:$((base + 2))"
  echo "JAFARI_CLUSTER__ADVERTISE_URL=http://127.0.0.1:$((base + 2))"
  echo "JAFARI_CLUSTER__SECRET=$CLUSTER_SECRET"
  echo "JAFARI_CLUSTER__REPLICAS=2"
  echo "JAFARI_CLUSTER__WRITE_QUORUM=2"
  echo 'JAFARI_CLUSTER__STORAGE_CLASSES={STANDARD_IA="ec:2+1"}'
  echo "JAFARI_CLUSTER__REPLICATION_INTERVAL_SECS=15"
  echo "JAFARI_CLUSTER__TRANSCODE_INTERVAL_SECS=30"
}

# shellcheck disable=SC2034  # out is a nameref to the caller's array
to_array() {
  local -n out=$1
  mapfile -t out < <("$2")
}

# run_server ENV... -- ARGS... : replaces the shell with the server, given only
# the stand's JAFARI_* variables (it rejects unknown ones such as
# JAFARI_STAND_ROOT), in its own session so it outlives this script.
run_server() {
  local unset_vars=() name
  for name in $(compgen -e); do
    [[ "$name" == JAFARI_* ]] && unset_vars+=(-u "$name")
  done
  local env_vars=()
  while [[ $# -gt 0 && "$1" != -- ]]; do
    env_vars+=("$1")
    shift
  done
  shift
  exec env "${unset_vars[@]}" "${env_vars[@]}" setsid "$BIN" --config "$CONFIG" "$@"
}

# ---- mock OIDC provider ----------------------------------------------------------

oidc_wanted() { [[ "${DEV_STAND_OIDC:-1}" == 1 ]] && [[ -f "$STAND_DIR/oidc.enabled" ]]; }

# Tokens from the client_credentials grant (CI, STS) carry aud jafari-sts and
# group jafari-ci; console sign-ins get group jafari-admins unless the login
# form's claims field says otherwise, e.g. {"groups":["jafari-auditors"]}.
oidc_json_config() {
  cat <<'EOF'
{
  "interactiveLogin": true,
  "httpServer": "NettyWrapper",
  "tokenCallbacks": [
    {
      "issuerId": "jafari",
      "tokenExpiry": 3600,
      "requestMappings": [
        {
          "requestParam": "grant_type",
          "match": "client_credentials",
          "claims": { "sub": "ci-pipeline", "aud": ["jafari-sts"], "groups": ["jafari-ci"] }
        },
        {
          "requestParam": "grant_type",
          "match": "*",
          "claims": { "aud": ["jafari-console"], "groups": ["jafari-admins"] }
        }
      ]
    }
  ]
}
EOF
}

start_oidc() {
  rm -f "$STAND_DIR/oidc.enabled"
  if [[ "${DEV_STAND_OIDC:-1}" != 1 ]]; then
    log "OIDC mock disabled (DEV_STAND_OIDC=0): no SSO, no STS"
    return
  fi
  if ! command -v docker >/dev/null || ! docker info >/dev/null 2>&1; then
    warn "docker is not available: starting without the OIDC mock (no SSO, no STS)"
    return
  fi
  if [[ "$(docker inspect -f '{{.State.Running}}' "$OIDC_CONTAINER" 2>/dev/null)" != true ]]; then
    docker rm -f "$OIDC_CONTAINER" >/dev/null 2>&1 || true
    log "starting the OIDC mock ($OIDC_IMAGE) on 127.0.0.1:$OIDC_PORT"
    docker run -d --name "$OIDC_CONTAINER" -p "127.0.0.1:$OIDC_PORT:8080" \
      -e SERVER_PORT=8080 -e "JSON_CONFIG=$(oidc_json_config)" \
      "$OIDC_IMAGE" >/dev/null
  fi
  for _ in $(seq 1 60); do
    if curl -fsS -o /dev/null "$OIDC_ISSUER/.well-known/openid-configuration" 2>/dev/null; then
      touch "$STAND_DIR/oidc.enabled"
      docker logs -f "$OIDC_CONTAINER" >>"$STAND_DIR/oidc.log" 2>&1 &
      echo $! >"$(pid_file oidc-logs)"
      log "OIDC mock is ready ($OIDC_ISSUER)"
      return
    fi
    sleep 1
  done
  warn "the OIDC mock did not answer; continuing without SSO and STS"
  docker rm -f "$OIDC_CONTAINER" >/dev/null 2>&1 || true
}

stop_oidc() {
  stop_node oidc-logs
  if [[ -f "$STAND_DIR/oidc.enabled" ]] || docker inspect "$OIDC_CONTAINER" >/dev/null 2>&1; then
    log "removing the OIDC mock container"
    docker rm -f "$OIDC_CONTAINER" >/dev/null 2>&1 || true
  fi
  rm -f "$STAND_DIR/oidc.enabled"
}

# ---- commands --------------------------------------------------------------------

cmd_start() {
  mkdir -p "$STAND_DIR"
  build
  [[ -f "$CONSOLE_DIST/index.html" ]] || warn "no console build in $CONSOLE_DIST (/console/ will be empty)"
  if pgrep -f 'jafari-storage --config config/development.toml serve' >/dev/null; then
    log "stopping the development server of the main checkout (it holds port 9001)"
    pkill -f 'jafari-storage --config config/development.toml serve' || true
    sleep 2
  fi
  for port in 9000 9001 9300 9301; do
    if port_busy "$port" && ! running primary && ! running archive; then
      die "port $port is in use by another process"
    fi
  done
  start_oidc
  local env_vars=()
  to_array env_vars archive_env
  start_node archive "${env_vars[@]}"
  wait_ready archive http://127.0.0.1:9301
  to_array env_vars primary_env
  start_node primary "${env_vars[@]}"
  wait_ready primary http://127.0.0.1:9001
  cmd_status
  echo
  log "seed demo data with: ${JAFARI_STAND_ROOT:+JAFARI_STAND_ROOT=$STAND_ROOT }$SCRIPT_DIR/dev-seed.sh"
}

cmd_stop() {
  local name
  for name in c3 c2 c1 primary archive; do
    stop_node "$name"
  done
  stop_oidc
}

cmd_reset() {
  cmd_stop
  log "deleting $STAND_DIR"
  rm -rf "$STAND_DIR"
}

show_node() {
  local name=$1 s3=$2 admin=$3 state
  if running "$name"; then
    state="running (pid $(<"$(pid_file "$name")"))"
  else
    state="stopped"
  fi
  printf '  %-8s %-24s S3/JTP http://127.0.0.1:%s  console http://127.0.0.1:%s/console/\n' \
    "$name" "$state" "$s3" "$admin"
}

cmd_status() {
  echo "Jafari Storage demo stand ($STAND_DIR)"
  show_node primary 9000 9001
  show_node archive 9300 9301
  if [[ -f "$(pid_file c1)" ]]; then
    show_node c1 9400 9401
    show_node c2 9410 9411
    show_node c3 9420 9421
  fi
  if docker inspect -f '{{.State.Running}}' "$OIDC_CONTAINER" 2>/dev/null | grep -q true; then
    echo "  oidc     running                  $OIDC_ISSUER (container $OIDC_CONTAINER)"
  else
    echo "  oidc     stopped"
  fi
  cat <<EOF

Credentials (local development only):
  admin token            $ADMIN_TOKEN
  console sign-in        $ADMIN_USER / $ADMIN_PASSWORD  (more users after dev-seed.sh)
  primary root key       $PRIMARY_ROOT_KEY / $PRIMARY_ROOT_SECRET
  archive root key       $ARCHIVE_ROOT_KEY / $ARCHIVE_ROOT_SECRET
  cluster root key       $CLUSTER_ROOT_KEY / $CLUSTER_ROOT_SECRET
  SSO (mock)             any username; groups from the login form's claims,
                         default {"groups":["jafari-admins"]}
EOF
  if [[ -f "$STAND_DIR/seed-credentials.txt" ]]; then
    echo
    echo "Seeded credentials ($STAND_DIR/seed-credentials.txt):"
    sed 's/^/  /' "$STAND_DIR/seed-credentials.txt"
  fi
  echo
  echo "Logs: $STAND_DIR/*.log"
}

cmd_logs() {
  local name=${1:-primary}
  [[ -f "$STAND_DIR/$name.log" ]] || die "no log $STAND_DIR/$name.log"
  tail -n 100 -f "$STAND_DIR/$name.log"
}

cmd_cluster_start() {
  mkdir -p "$STAND_DIR"
  build
  command -v docker >/dev/null || die "the cluster needs docker (container $PG_CONTAINER)"
  docker inspect "$PG_CONTAINER" >/dev/null 2>&1 ||
    die "no container $PG_CONTAINER; create it: docker run -d --name jafari-pg -e POSTGRES_PASSWORD=jafari -p 15432:5432 postgres:17"
  if [[ "$(docker inspect -f '{{.State.Running}}' "$PG_CONTAINER")" != true ]]; then
    log "starting $PG_CONTAINER"
    docker start "$PG_CONTAINER" >/dev/null
  fi
  for _ in $(seq 1 60); do
    docker exec "$PG_CONTAINER" pg_isready -U postgres -q && break
    sleep 1
  done
  if [[ ! -d "$STAND_DIR/c1" ]]; then
    # No node data (first start, or after reset): metadata left in the
    # database would point at blobs that no longer exist.
    docker exec "$PG_CONTAINER" psql -U postgres -qc "DROP DATABASE IF EXISTS $PG_DB" >/dev/null 2>&1
  fi
  if ! docker exec "$PG_CONTAINER" psql -U postgres -tAc \
    "SELECT 1 FROM pg_database WHERE datname = '$PG_DB'" | grep -q 1; then
    log "creating database $PG_DB"
    docker exec "$PG_CONTAINER" psql -U postgres -qc "CREATE DATABASE $PG_DB" >/dev/null
  fi
  local i env_vars=()
  for i in 0 1 2; do
    to_array env_vars "cluster_env_$i"
    start_node "c$((i + 1))" "${env_vars[@]}"
    # The first node creates the schema; let it finish before the others.
    wait_ready "c$((i + 1))" "http://127.0.0.1:$((9401 + i * 10))"
  done
  cat <<EOF

Cluster (PostgreSQL $PG_URL, replicas 2, write quorum 2, STANDARD_IA = ec:2+1):
  c1 zone a  S3 http://127.0.0.1:9400  console http://127.0.0.1:9401/console/
  c2 zone b  S3 http://127.0.0.1:9410  console http://127.0.0.1:9411/console/
  c3 zone c  S3 http://127.0.0.1:9420  console http://127.0.0.1:9421/console/
  root key $CLUSTER_ROOT_KEY / $CLUSTER_ROOT_SECRET, admin token $ADMIN_TOKEN
EOF
}

# node_cli NAME ARGS... : a CLI command with the node's settings.
node_cli() {
  local name=$1 env_vars=()
  shift
  case "$name" in
    primary) to_array env_vars primary_env ;;
    archive) to_array env_vars archive_env ;;
    c1 | c2 | c3) to_array env_vars "cluster_env_$((${name#c} - 1))" ;;
    *) die "unknown node $name (primary, archive, c1, c2, c3)" ;;
  esac
  [[ -x "$BIN" ]] || die "no server binary at $BIN; run start first"
  run_server "${env_vars[@]}" -- "$@"
}

cluster_env_0() { cluster_env 0; }
cluster_env_1() { cluster_env 1; }
cluster_env_2() { cluster_env 2; }

cmd_cluster_stop() {
  local name
  for name in c3 c2 c1; do
    stop_node "$name"
  done
}

case "${1:-help}" in
  start) cmd_start ;;
  stop) cmd_stop ;;
  restart)
    cmd_stop
    cmd_start
    ;;
  status) cmd_status ;;
  reset) cmd_reset ;;
  logs) cmd_logs "${2:-primary}" ;;
  config) node_cli "${2:-primary}" config ;;
  cli)
    [[ $# -ge 3 ]] || die "usage: dev-stand.sh cli NAME COMMAND [ARGS...]"
    node_cli "${@:2}"
    ;;
  cluster-start) cmd_cluster_start ;;
  cluster-stop) cmd_cluster_stop ;;
  help | -h | --help) usage ;;
  *)
    usage >&2
    exit 2
    ;;
esac
