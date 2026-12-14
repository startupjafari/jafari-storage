#!/usr/bin/env bash
# Jafari Storage: the single entry point for running, stopping, seeding and
# deploying (the shared Jafari deploy.sh contract). `./deploy.sh help` lists
# the commands.
#
# Locally everything listens on 127.0.0.1 with fixed, public development
# credentials. Never expose these ports or reuse these secrets anywhere else.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# ==== settings: defaults (override in deploy.env, then the environment) ========
# Remember DEPLOY_* from the environment: they win over deploy.env.
ENV_OVERRIDES=$(declare -px | grep -E '^declare -x DEPLOY_[A-Z0-9_]+=' || true)

DEPLOY_NAME=dev                 # suffix of container and volume names
DEPLOY_STATE_DIR=.deploy        # pids/, logs/, data/, seed/, state (relative to the repo)
DEPLOY_SKIP_BUILD=0             # 1: use the existing binary and console build
DEPLOY_OIDC=1                   # 0: no mock OIDC provider (no SSO, no STS)
DEPLOY_SEED=1                   # 1: seed demo data on the first `up` of the stand
DEPLOY_PORT_S3=9000             # primary: S3 + JTP
DEPLOY_PORT_CONSOLE=9001        # primary: console, admin API, health, metrics
DEPLOY_PORT_ARCHIVE_S3=9300     # archive node: S3
DEPLOY_PORT_ARCHIVE_CONSOLE=9301
DEPLOY_PORT_OIDC=8090           # mock OIDC provider (Docker)
DEPLOY_PORT_CLUSTER=9400        # cluster node N (1-3): base+10*(N-1) S3, +1 console, +2 internal
DEPLOY_PORT_PG=15433            # PostgreSQL of the cluster (Docker)
DEPLOY_HOST=                    # ssh target of `server` commands (or --host)
DEPLOY_SERVER_DIR=jafari-storage # directory on the server (relative to the ssh user's home)
DEPLOY_SERVER_ENV_FILE=.env     # secrets copied by `server install` (template: .env.example)
DEPLOY_SERVER_IMAGE=ghcr.io/startupjafari/jafari-storage
DEPLOY_SERVER_VERSION=          # image tag; empty: the version of this checkout
DEPLOY_SSH_OPTS=                # extra ssh/scp options, e.g. "-p 2222 -i ~/.ssh/id_ed25519"
DEPLOY_DRY_RUN=0                # 1: `server` prints the remote commands instead of running them

if [[ -f "$ROOT/deploy.env" ]]; then
  # shellcheck source=/dev/null
  source "$ROOT/deploy.env"
fi
eval "$ENV_OVERRIDES"

# ==== fixed values ===============================================================
STATE_DIR=$DEPLOY_STATE_DIR
[[ "$STATE_DIR" == /* ]] || STATE_DIR="$ROOT/$STATE_DIR"
PROJECT=jafari-storage
LABEL_PROJECT="jafari.deploy.project=$PROJECT"
LABEL_NAME="jafari.deploy.name=$DEPLOY_NAME"
OIDC_CONTAINER="$PROJECT-$DEPLOY_NAME-oidc"
PG_CONTAINER="$PROJECT-$DEPLOY_NAME-pg"
PG_VOLUME="$PROJECT-$DEPLOY_NAME-pg"
OIDC_IMAGE="ghcr.io/navikt/mock-oauth2-server:2.2.1"
PG_IMAGE="postgres:17"
AWS_IMAGE="amazon/aws-cli:2.27.49"
PG_PASSWORD="jafari-devstand"
PG_DB="jafari_devstand"
PG_URL="postgres://postgres:$PG_PASSWORD@127.0.0.1:$DEPLOY_PORT_PG/$PG_DB"
OIDC_ISSUER="http://127.0.0.1:$DEPLOY_PORT_OIDC/jafari"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
[[ "$TARGET_DIR" == /* ]] || TARGET_DIR="$ROOT/$TARGET_DIR"
BIN="$TARGET_DIR/release/jafari-storage"
CONFIG="$ROOT/config/development.toml"
CONSOLE_DIST="$ROOT/console/dist"
SEED_JSON="$ROOT/seed.json"
REGION="us-east-1"

# Development credentials (local only, public on purpose).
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

# ==== output =====================================================================

if [[ -t 1 ]]; then C_B=$'\033[1;34m' C_Y=$'\033[1;33m' C_R=$'\033[1;31m' C_0=$'\033[0m'; else C_B="" C_Y="" C_R="" C_0=""; fi
log() { printf '%s[deploy]%s %s\n' "$C_B" "$C_0" "$*"; }
warn() { printf '%s[deploy]%s %s\n' "$C_Y" "$C_0" "$*" >&2; }
die() {
  printf '%s[deploy]%s %s\n' "$C_R" "$C_0" "$*" >&2
  exit 1
}
# Wrong call or not applicable: exit code 2.
usage_error() {
  printf '%s[deploy]%s %s\n' "$C_R" "$C_0" "$*" >&2
  exit 2
}

usage() {
  cat <<EOF
Jafari Storage: ./deploy.sh <command> [component] [options]

Commands:
  help                         this text
  doctor                       tools and versions, free ports
  up [component]               build if needed and start (default: stand)
  down [component]             stop; data stays (default: everything)
  restart [component]          down + up (default: stand)
  status                       what runs, addresses, credentials; exit 1 if something is down
  logs [name] [--no-follow]    tail a log (default: stand = primary, archive, oidc;
                               also primary, archive, oidc, cluster, c1, c2, c3, seed)
  reset [component] [--yes]    down + delete local data (default: everything)
  build                        release server binary + web console
  test                         what CI runs: fmt, clippy, cargo test, console lint/test/build,
                               scripts/helm-check.sh when helm and kubeconform are installed
  switch <ref> | -             git switch (refused with local changes), build, restart what ran
  config                       effective settings (secrets hidden)
  seed [component] [--force]   load the demo data of seed.json (default: stand; safe to repeat;
                               --force repeats one-off steps such as uploads)
  unseed [component] [--yes]   remove exactly what seed created (default: stand)
  server <action> [--host H] [--dry-run]
                               the Docker Compose deployment on a server over ssh:
        install                copy the compose file and $DEPLOY_SERVER_ENV_FILE, pull, start
        update [version]       metadata backup, then pull the image version and restart (data kept)
        status | logs | down   containers and health | follow logs | stop (volume kept)
        backup                 consistent metadata backup on the server, copied to $DEPLOY_STATE_DIR/backups/
  cli <node> <args...>         a jafari-storage CLI command with a node's settings,
                               e.g. cli primary verify | cli primary config | cli c1 usage

Components:
  stand    (default) primary node (S3 :$DEPLOY_PORT_S3, console :$DEPLOY_PORT_CONSOLE), archive node
           (:$DEPLOY_PORT_ARCHIVE_S3/:$DEPLOY_PORT_ARCHIVE_CONSOLE, Portable Objects backend) and the mock OIDC
           provider (:$DEPLOY_PORT_OIDC, SSO and STS); seeded on its first up (DEPLOY_SEED=1)
  cluster  three nodes on PostgreSQL (:$DEPLOY_PORT_CLUSTER.., container $PG_CONTAINER)

Settings: defaults at the top of deploy.sh, overridden by deploy.env (see deploy.env.example),
then by DEPLOY_* environment variables. State: $STATE_DIR
EOF
}

# ==== small helpers ==============================================================

have() { command -v "$1" >/dev/null 2>&1; }
port_busy() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }
docker_ok() { have docker && docker info >/dev/null 2>&1; }

need_yes() { # need_yes FLAG QUESTION
  [[ "$1" == 1 ]] && return 0
  [[ -t 0 ]] || usage_error "$2 Pass --yes to confirm (no terminal to ask)."
  local answer
  read -r -p "$2 [y/N] " answer
  [[ "$answer" == y || "$answer" == Y || "$answer" == yes ]] || {
    log "cancelled"
    exit 1
  }
}

# Node through nvm and the project's .nvmrc.
use_node() {
  local nvm_sh="${NVM_DIR:-$HOME/.nvm}/nvm.sh"
  if [[ -s "$nvm_sh" ]]; then
    set +u
    # shellcheck source=/dev/null
    source "$nvm_sh"
    (cd "$ROOT" && nvm use --silent >/dev/null 2>&1) || (cd "$ROOT" && nvm install >/dev/null)
    cd "$ROOT" && nvm use --silent >/dev/null
    set -u
  fi
  have node || die "node is required (nvm with .nvmrc, or Node $(<"$ROOT/.nvmrc") on PATH)"
  local major
  major=$(node -p 'process.versions.node.split(".")[0]')
  ((major >= 20)) || die "Node $(node -v) is too old; the console needs 20.19+ (.nvmrc: $(<"$ROOT/.nvmrc"))"
}

use_cargo() {
  have cargo || export PATH="$HOME/.cargo/bin:$PATH"
  have cargo || die "cargo is required (rustup; the toolchain is pinned in rust-toolchain.toml)"
}

# ==== build ======================================================================

cmd_build() {
  use_cargo
  log "building the server (release) into $TARGET_DIR"
  (cd "$ROOT" && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --locked -p storage-server)
  use_node
  log "building the web console"
  (cd "$ROOT/console" && npm ci --no-audit --no-fund --loglevel=error && npm run build)
}

build_if_needed() {
  if [[ "$DEPLOY_SKIP_BUILD" == 1 ]]; then
    [[ -x "$BIN" ]] || die "DEPLOY_SKIP_BUILD=1 but $BIN does not exist; run ./deploy.sh build"
    return
  fi
  cmd_build
}

# ==== processes ==================================================================

pid_file() { echo "$STATE_DIR/pids/$1.pid"; }
log_file() { echo "$STATE_DIR/logs/$1.log"; }

# running NAME: the pid file's process is alive and is our server binary (or,
# for the log followers, a docker process).
running() {
  local pid_path pid args
  pid_path=$(pid_file "$1")
  [[ -f "$pid_path" ]] || return 1
  pid=$(<"$pid_path")
  [[ "$pid" =~ ^[0-9]+$ ]] || return 1
  args=$(ps -o args= -p "$pid" 2>/dev/null) || return 1
  [[ "$args" == *jafari-storage* || "$args" == *docker* ]]
}

# run_server ENV... -- ARGS... : replaces the shell with the server, given only
# the node's JAFARI_* variables (the server rejects unknown ones), in its own
# session so it outlives this script.
run_server() {
  local unset_vars=() name env_vars=()
  for name in $(compgen -e); do
    [[ "$name" == JAFARI_* ]] && unset_vars+=(-u "$name")
  done
  while [[ $# -gt 0 && "$1" != -- ]]; do
    env_vars+=("$1")
    shift
  done
  shift
  exec env "${unset_vars[@]}" "${env_vars[@]}" setsid "$BIN" --config "$CONFIG" "$@"
}

start_node() { # start_node NAME ENV...
  local name=$1
  shift
  if running "$name"; then
    log "$name already runs (pid $(<"$(pid_file "$name")"))"
    return
  fi
  mkdir -p "$STATE_DIR/data/$name" "$STATE_DIR/pids" "$STATE_DIR/logs"
  log "starting $name"
  (
    cd "$STATE_DIR"
    run_server "$@" -- serve </dev/null >>"$(log_file "$name")" 2>&1 &
    echo $! >"$(pid_file "$name")"
  )
}

stop_pid() { # stop_pid NAME: stops the process of our pid file only
  local name=$1 pid_path pid
  pid_path=$(pid_file "$name")
  [[ -f "$pid_path" ]] || return 0
  pid=$(<"$pid_path")
  if running "$name"; then
    log "stopping $name (pid $pid)"
    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 60); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.5
    done
    kill -0 "$pid" 2>/dev/null && kill -9 "$pid" 2>/dev/null
  fi
  rm -f "$pid_path"
}

wait_ready() { # wait_ready NAME URL
  local name=$1 url=$2
  for _ in $(seq 1 120); do
    if curl -fsS -o /dev/null "$url/health/ready" 2>/dev/null; then
      log "$name is ready ($url)"
      return
    fi
    running "$name" || {
      tail -n 30 "$(log_file "$name")" >&2
      die "$name exited; see $(log_file "$name")"
    }
    sleep 0.5
  done
  die "$name is not ready after 60 s; see $(log_file "$name")"
}

# ==== node settings ==============================================================

cluster_base() { echo $((DEPLOY_PORT_CLUSTER + ($1 - 1) * 10)); }

node_s3_port() {
  case "$1" in
    primary) echo "$DEPLOY_PORT_S3" ;;
    archive) echo "$DEPLOY_PORT_ARCHIVE_S3" ;;
    c[123]) cluster_base "${1#c}" ;;
  esac
}
node_admin_port() {
  case "$1" in
    primary) echo "$DEPLOY_PORT_CONSOLE" ;;
    archive) echo "$DEPLOY_PORT_ARCHIVE_CONSOLE" ;;
    c[123]) echo $(($(cluster_base "${1#c}") + 1)) ;;
  esac
}
node_key() {
  case "$1" in
    primary) echo "$PRIMARY_ROOT_KEY" ;;
    archive) echo "$ARCHIVE_ROOT_KEY" ;;
    c[123]) echo "$CLUSTER_ROOT_KEY" ;;
  esac
}
node_secret() {
  case "$1" in
    primary) echo "$PRIMARY_ROOT_SECRET" ;;
    archive) echo "$ARCHIVE_ROOT_SECRET" ;;
    c[123]) echo "$CLUSTER_ROOT_SECRET" ;;
  esac
}
node_s3() { echo "http://127.0.0.1:$(node_s3_port "$1")"; }
node_admin() { echo "http://127.0.0.1:$(node_admin_port "$1")"; }

common_env() {
  echo "JAFARI_ADMIN__TOKEN=$ADMIN_TOKEN"
  echo "JAFARI_ADMIN__CONSOLE_DIR=$CONSOLE_DIST"
  echo "JAFARI_BOOTSTRAP__ADMIN_USERNAME=$ADMIN_USER"
  echo "JAFARI_BOOTSTRAP__ADMIN_PASSWORD=$ADMIN_PASSWORD"
  echo "JAFARI_LOGGING__LEVEL=info,sqlx=warn,hyper=info,jafari::access=warn"
  echo "JAFARI_SEARCH__ENABLED=true"
  echo "JAFARI_SEARCH__EMBEDDER=hashing"
}

oidc_enabled() { [[ "$DEPLOY_OIDC" == 1 && -f "$STATE_DIR/pids/oidc.enabled" ]]; }

primary_env() {
  common_env
  echo "JAFARI_SERVER__LISTEN=127.0.0.1:$DEPLOY_PORT_S3"
  echo "JAFARI_ADMIN__LISTEN=127.0.0.1:$DEPLOY_PORT_CONSOLE"
  echo "JAFARI_STORAGE__DATA_DIR=$STATE_DIR/data/primary"
  echo "JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$PRIMARY_ROOT_KEY"
  echo "JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$PRIMARY_ROOT_SECRET"
  echo "JAFARI_CLUSTER__NODE_ID=primary"
  echo "JAFARI_CLUSTER__JURISDICTION=local"
  # Envelope encryption with KEKs sealed by the node's master key.
  echo "JAFARI_ENCRYPTION__ENABLED=true"
  echo "JAFARI_ENCRYPTION__PROVIDER=local"
  # GLACIER: instant reads, data on the archive node. DEEP_ARCHIVE: also on
  # the archive node, but readable only after RestoreObject. (A dict value
  # keeps the class names upper case.)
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
  if oidc_enabled; then
    echo "JAFARI_ADMIN__OIDC__ENABLED=true"
    echo "JAFARI_ADMIN__OIDC__DISPLAY_NAME=Mock SSO (dev)"
    echo "JAFARI_ADMIN__OIDC__ISSUER=$OIDC_ISSUER"
    echo "JAFARI_ADMIN__OIDC__CLIENT_ID=jafari-console"
    echo "JAFARI_ADMIN__OIDC__CLIENT_SECRET=dev-oidc-client-secret"
    echo "JAFARI_ADMIN__OIDC__REDIRECT_URL=http://127.0.0.1:$DEPLOY_PORT_CONSOLE/admin/v1/auth/oidc/callback"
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
  echo "JAFARI_SERVER__LISTEN=127.0.0.1:$DEPLOY_PORT_ARCHIVE_S3"
  echo "JAFARI_ADMIN__LISTEN=127.0.0.1:$DEPLOY_PORT_ARCHIVE_CONSOLE"
  echo "JAFARI_STORAGE__DATA_DIR=$STATE_DIR/data/archive"
  echo "JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$ARCHIVE_ROOT_KEY"
  echo "JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$ARCHIVE_ROOT_SECRET"
  echo "JAFARI_CLUSTER__NODE_ID=archive"
  echo "JAFARI_CLUSTER__JURISDICTION=eu-archive"
  echo "JAFARI_MEDIA__ENABLED=false"
  echo "JAFARI_SEARCH__REINDEX_ON_START=false"
}

cluster_env() { # cluster_env N (1-3)
  local n=$1 zones=(a b c) base
  base=$(cluster_base "$n")
  common_env
  echo "JAFARI_SERVER__LISTEN=127.0.0.1:$base"
  echo "JAFARI_ADMIN__LISTEN=127.0.0.1:$((base + 1))"
  echo "JAFARI_STORAGE__DATA_DIR=$STATE_DIR/data/c$n"
  echo "JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$CLUSTER_ROOT_KEY"
  echo "JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$CLUSTER_ROOT_SECRET"
  echo "JAFARI_SECURITY__MASTER_KEY=$CLUSTER_MASTER_KEY"
  echo "JAFARI_METADATA__BACKEND=postgres"
  echo "JAFARI_METADATA__POSTGRES_URL=$PG_URL"
  echo "JAFARI_CLUSTER__ENABLED=true"
  echo "JAFARI_CLUSTER__NODE_ID=c$n"
  echo "JAFARI_CLUSTER__ZONE=${zones[$((n - 1))]}"
  echo "JAFARI_CLUSTER__LISTEN=127.0.0.1:$((base + 2))"
  echo "JAFARI_CLUSTER__ADVERTISE_URL=http://127.0.0.1:$((base + 2))"
  echo "JAFARI_CLUSTER__SECRET=$CLUSTER_SECRET"
  echo "JAFARI_CLUSTER__REPLICAS=2"
  echo "JAFARI_CLUSTER__WRITE_QUORUM=2"
  echo 'JAFARI_CLUSTER__STORAGE_CLASSES={STANDARD_IA="ec:2+1"}'
  echo "JAFARI_CLUSTER__REPLICATION_INTERVAL_SECS=15"
  echo "JAFARI_CLUSTER__TRANSCODE_INTERVAL_SECS=30"
}

node_env() { # node_env NAME: the node's variables, one per line
  case "$1" in
    primary) primary_env ;;
    archive) archive_env ;;
    c[123]) cluster_env "${1#c}" ;;
    *) usage_error "unknown node $1 (primary, archive, c1, c2, c3)" ;;
  esac
}

node_cli() { # node_cli NAME ARGS...: a CLI command with the node's settings
  local name=$1 env_vars=()
  shift
  mapfile -t env_vars < <(node_env "$name")
  [[ -x "$BIN" ]] || die "no server binary at $BIN; run ./deploy.sh build"
  (cd "$STATE_DIR" 2>/dev/null || cd "$ROOT"; run_server "${env_vars[@]}" -- "$@")
}

# ==== containers (only ours: labelled with project and DEPLOY_NAME) ==============

container_ours() { # container_ours NAME: exists and carries our labels
  [[ "$(docker container inspect -f '{{index .Config.Labels "jafari.deploy.project"}}/{{index .Config.Labels "jafari.deploy.name"}}' "$1" 2>/dev/null)" == "$PROJECT/$DEPLOY_NAME" ]]
}
container_running() { [[ "$(docker container inspect -f '{{.State.Running}}' "$1" 2>/dev/null)" == true ]]; }

# Refuses to touch a container of the same name that we did not create.
claim_container_name() {
  if docker container inspect "$1" >/dev/null 2>&1 && ! container_ours "$1"; then
    die "a container named $1 exists but was not created by deploy.sh (DEPLOY_NAME=$DEPLOY_NAME); choose another DEPLOY_NAME"
  fi
}

remove_container() { # only ours
  if container_ours "$1"; then
    log "removing container $1"
    docker rm -f "$1" >/dev/null
  fi
}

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
  mkdir -p "$STATE_DIR/pids" "$STATE_DIR/logs"
  rm -f "$STATE_DIR/pids/oidc.enabled"
  if [[ "$DEPLOY_OIDC" != 1 ]]; then
    log "mock OIDC provider disabled (DEPLOY_OIDC=0): no SSO, no STS"
    return
  fi
  if ! docker_ok; then
    warn "docker is not available: starting without the mock OIDC provider (no SSO, no STS)"
    return
  fi
  claim_container_name "$OIDC_CONTAINER"
  if ! container_running "$OIDC_CONTAINER"; then
    remove_container "$OIDC_CONTAINER"
    port_busy "$DEPLOY_PORT_OIDC" && die "port $DEPLOY_PORT_OIDC (DEPLOY_PORT_OIDC) is in use by another process"
    log "starting the mock OIDC provider ($OIDC_IMAGE) on 127.0.0.1:$DEPLOY_PORT_OIDC"
    docker run -d --name "$OIDC_CONTAINER" --label "$LABEL_PROJECT" --label "$LABEL_NAME" \
      --label jafari.deploy.component=oidc -p "127.0.0.1:$DEPLOY_PORT_OIDC:8080" \
      -e SERVER_PORT=8080 -e "JSON_CONFIG=$(oidc_json_config)" "$OIDC_IMAGE" >/dev/null
  fi
  for _ in $(seq 1 60); do
    if curl -fsS -o /dev/null "$OIDC_ISSUER/.well-known/openid-configuration" 2>/dev/null; then
      touch "$STATE_DIR/pids/oidc.enabled"
      if ! running oidc-logs; then
        docker logs -f "$OIDC_CONTAINER" >>"$(log_file oidc)" 2>&1 &
        echo $! >"$(pid_file oidc-logs)"
      fi
      log "mock OIDC provider is ready ($OIDC_ISSUER)"
      return
    fi
    sleep 1
  done
  warn "the mock OIDC provider did not answer; continuing without SSO and STS"
  remove_container "$OIDC_CONTAINER"
}

stop_oidc() {
  stop_pid oidc-logs
  docker_ok && remove_container "$OIDC_CONTAINER"
  rm -f "$STATE_DIR/pids/oidc.enabled"
}

start_pg() {
  docker_ok || die "the cluster needs docker (PostgreSQL container $PG_CONTAINER)"
  claim_container_name "$PG_CONTAINER"
  if ! container_running "$PG_CONTAINER"; then
    if container_ours "$PG_CONTAINER"; then
      log "starting $PG_CONTAINER"
      docker start "$PG_CONTAINER" >/dev/null
    else
      port_busy "$DEPLOY_PORT_PG" && die "port $DEPLOY_PORT_PG (DEPLOY_PORT_PG) is in use by another process"
      log "creating $PG_CONTAINER ($PG_IMAGE) on 127.0.0.1:$DEPLOY_PORT_PG, volume $PG_VOLUME"
      docker volume create --label "$LABEL_PROJECT" --label "$LABEL_NAME" "$PG_VOLUME" >/dev/null
      docker run -d --name "$PG_CONTAINER" --label "$LABEL_PROJECT" --label "$LABEL_NAME" \
        --label jafari.deploy.component=pg -e "POSTGRES_PASSWORD=$PG_PASSWORD" \
        -p "127.0.0.1:$DEPLOY_PORT_PG:5432" -v "$PG_VOLUME:/var/lib/postgresql/data" "$PG_IMAGE" >/dev/null
    fi
  fi
  for _ in $(seq 1 60); do
    docker exec "$PG_CONTAINER" pg_isready -U postgres -q 2>/dev/null && break
    sleep 1
  done
  docker exec "$PG_CONTAINER" pg_isready -U postgres -q || die "PostgreSQL in $PG_CONTAINER is not ready"
  if [[ ! -d "$STATE_DIR/data/c1" ]]; then
    # No node data (first start, or after reset): metadata left in the
    # database would point at blobs that no longer exist.
    docker exec "$PG_CONTAINER" psql -U postgres -qc "DROP DATABASE IF EXISTS $PG_DB" >/dev/null 2>&1 || true
  fi
  if ! docker exec "$PG_CONTAINER" psql -U postgres -tAc \
    "SELECT 1 FROM pg_database WHERE datname = '$PG_DB'" | grep -q 1; then
    log "creating database $PG_DB"
    docker exec "$PG_CONTAINER" psql -U postgres -qc "CREATE DATABASE $PG_DB" >/dev/null
  fi
}

stop_pg() { docker_ok && remove_container "$PG_CONTAINER" || true; }

# ==== components =================================================================

check_ports() { # check_ports PORT:VARIABLE... unless our node already runs
  local spec
  for spec in "$@"; do
    port_busy "${spec%%:*}" && die "port ${spec%%:*} (${spec#*:}) is in use by another process; set ${spec#*:} in deploy.env"
  done
  return 0
}

up_stand() {
  mkdir -p "$STATE_DIR"
  build_if_needed
  [[ -f "$CONSOLE_DIST/index.html" ]] || warn "no console build in $CONSOLE_DIST (/console/ will be empty)"
  running archive || check_ports "$DEPLOY_PORT_ARCHIVE_S3:DEPLOY_PORT_ARCHIVE_S3" "$DEPLOY_PORT_ARCHIVE_CONSOLE:DEPLOY_PORT_ARCHIVE_CONSOLE"
  running primary || check_ports "$DEPLOY_PORT_S3:DEPLOY_PORT_S3" "$DEPLOY_PORT_CONSOLE:DEPLOY_PORT_CONSOLE"
  start_oidc
  local env_vars=()
  mapfile -t env_vars < <(archive_env)
  start_node archive "${env_vars[@]}"
  wait_ready archive "$(node_admin archive)"
  mapfile -t env_vars < <(primary_env)
  start_node primary "${env_vars[@]}"
  wait_ready primary "$(node_admin primary)"
}

down_stand() {
  stop_pid primary
  stop_pid archive
  stop_oidc
}

up_cluster() {
  mkdir -p "$STATE_DIR"
  build_if_needed
  local n env_vars=()
  for n in 1 2 3; do
    running "c$n" || check_ports "$(cluster_base "$n"):DEPLOY_PORT_CLUSTER" "$(($(cluster_base "$n") + 1)):DEPLOY_PORT_CLUSTER" \
      "$(($(cluster_base "$n") + 2)):DEPLOY_PORT_CLUSTER"
  done
  start_pg
  for n in 1 2 3; do
    mapfile -t env_vars < <(cluster_env "$n")
    start_node "c$n" "${env_vars[@]}"
    # The first node creates the schema; let it finish before the others.
    wait_ready "c$n" "$(node_admin "c$n")"
  done
}

down_cluster() {
  stop_pid c3
  stop_pid c2
  stop_pid c1
  stop_pg
}

cluster_started() { [[ -f "$(pid_file c1)" || -f "$(pid_file c2)" || -f "$(pid_file c3)" ]]; }

component_arg() { # component_arg DEFAULT [ARG]: validates a component name
  local c=${2:-$1}
  case "$c" in
    stand | cluster | all) echo "$c" ;;
    *) usage_error "unknown component '$c' (stand, cluster)" ;;
  esac
}

# ==== status =====================================================================

STATUS_FAILED=0
status_line() { printf '  %-9s %-22s %s\n' "$1" "$2" "$3"; }

node_status() { # node_status NAME EXPECTED(0/1)
  local name=$1 expected=$2 state
  if running "$name"; then
    if curl -fsS -o /dev/null "$(node_admin "$name")/health/ready" 2>/dev/null; then
      state="running"
    else
      state="unhealthy"
      STATUS_FAILED=1
    fi
    state="$state (pid $(<"$(pid_file "$name")"))"
  elif [[ -f "$(pid_file "$name")" ]]; then
    state="dead"
    STATUS_FAILED=1
  else
    state="stopped"
    [[ "$expected" == 1 ]] && STATUS_FAILED=1
  fi
  status_line "$name" "$state" "S3/JTP $(node_s3 "$name")  console $(node_admin "$name")/console/"
}

cmd_status() {
  STATUS_FAILED=0
  echo "Jafari Storage ($STATE_DIR, DEPLOY_NAME=$DEPLOY_NAME)"
  node_status primary 1
  node_status archive 1
  if [[ "$DEPLOY_OIDC" != 1 ]]; then
    status_line oidc "disabled" "DEPLOY_OIDC=0"
  elif docker_ok && container_running "$OIDC_CONTAINER" && container_ours "$OIDC_CONTAINER"; then
    status_line oidc "running" "$OIDC_ISSUER (container $OIDC_CONTAINER)"
  else
    status_line oidc "stopped" "$OIDC_ISSUER"
    STATUS_FAILED=1
  fi
  if cluster_started; then
    node_status c1 1
    node_status c2 1
    node_status c3 1
    if docker_ok && container_running "$PG_CONTAINER"; then
      status_line postgres "running" "127.0.0.1:$DEPLOY_PORT_PG/$PG_DB (container $PG_CONTAINER)"
    else
      status_line postgres "stopped" "127.0.0.1:$DEPLOY_PORT_PG"
      STATUS_FAILED=1
    fi
  else
    status_line cluster "not started" "./deploy.sh up cluster"
  fi
  cat <<EOF

Credentials (local development only):
  admin token            $ADMIN_TOKEN
  console sign-in        $ADMIN_USER / $ADMIN_PASSWORD  (more users after ./deploy.sh seed)
  primary root key       $PRIMARY_ROOT_KEY / $PRIMARY_ROOT_SECRET
  archive root key       $ARCHIVE_ROOT_KEY / $ARCHIVE_ROOT_SECRET
  cluster root key       $CLUSTER_ROOT_KEY / $CLUSTER_ROOT_SECRET
  SSO (mock)             any username; groups from the login form's claims,
                         default {"groups":["jafari-admins"]}
EOF
  local comp
  for comp in stand cluster; do
    if [[ -f "$STATE_DIR/seed/$comp/credentials.txt" ]]; then
      echo
      echo "Seeded credentials, $comp ($STATE_DIR/seed/$comp/credentials.txt):"
      sed 's/^/  /' "$STATE_DIR/seed/$comp/credentials.txt"
    fi
  done
  echo
  echo "Logs: $STATE_DIR/logs/"
  return "$STATUS_FAILED"
}

# ==== doctor and config ==========================================================

cmd_doctor() {
  local failed=0 tool version
  echo "Tools:"
  for tool in cargo node npm docker curl jq python3 ffmpeg git ssh setsid; do
    case "$tool" in
      cargo) use_cargo 2>/dev/null || true ;;
      node | npm) use_node >/dev/null 2>&1 || true ;;
    esac
    if have "$tool"; then
      case "$tool" in
        docker) version=$(docker version --format '{{.Server.Version}}' 2>/dev/null || echo "daemon not reachable") ;;
        ssh) version=$(ssh -V 2>&1) ;;
        setsid) version=ok ;;
        ffmpeg) version=$(ffmpeg -version 2>/dev/null | head -n 1 || true) ;;
        *) version=$("$tool" --version 2>/dev/null | head -n 1 || true) ;;
      esac
      printf '  %-9s ok        %s\n' "$tool" "$version"
      [[ "$tool" == docker && "$version" == "daemon not reachable" ]] && failed=1
    else
      case "$tool" in
        ffmpeg | ssh) printf '  %-9s missing   (needed for %s)\n' "$tool" "$([[ $tool == ffmpeg ]] && echo "seed media" || echo "server commands")" ;;
        *)
          printf '  %-9s missing\n' "$tool"
          failed=1
          ;;
      esac
    fi
  done
  if have node; then
    node -e 'const [a,b]=process.versions.node.split(".").map(Number);process.exit(a>20||(a===20&&b>=19)?0:1)' ||
      {
        echo "  node is older than 20.19 (console build)"
        failed=1
      }
  fi
  echo "Ports:"
  local spec port var n
  local specs=("$DEPLOY_PORT_S3:DEPLOY_PORT_S3:primary" "$DEPLOY_PORT_CONSOLE:DEPLOY_PORT_CONSOLE:primary"
    "$DEPLOY_PORT_ARCHIVE_S3:DEPLOY_PORT_ARCHIVE_S3:archive" "$DEPLOY_PORT_ARCHIVE_CONSOLE:DEPLOY_PORT_ARCHIVE_CONSOLE:archive"
    "$DEPLOY_PORT_OIDC:DEPLOY_PORT_OIDC:oidc" "$DEPLOY_PORT_PG:DEPLOY_PORT_PG:postgres")
  for n in 1 2 3; do
    specs+=("$(cluster_base "$n"):DEPLOY_PORT_CLUSTER:c$n" "$(($(cluster_base "$n") + 1)):DEPLOY_PORT_CLUSTER:c$n"
      "$(($(cluster_base "$n") + 2)):DEPLOY_PORT_CLUSTER:c$n")
  done
  for spec in "${specs[@]}"; do
    IFS=: read -r port var n <<<"$spec"
    if ! port_busy "$port"; then
      printf '  %-6s free      %s (%s)\n' "$port" "$var" "$n"
    elif running "$n" || { [[ "$n" == oidc ]] && docker_ok && container_ours "$OIDC_CONTAINER"; } ||
      { [[ "$n" == postgres ]] && docker_ok && container_ours "$PG_CONTAINER"; }; then
      printf '  %-6s ours      %s (%s runs)\n' "$port" "$var" "$n"
    else
      printf '  %-6s BUSY      %s (%s): taken by another process\n' "$port" "$var" "$n"
      failed=1
    fi
  done
  return "$failed"
}

cmd_config() {
  echo "Settings (defaults < deploy.env < environment):"
  local var
  for var in $(compgen -v | grep -E '^DEPLOY_[A-Z0-9_]+$' | sort); do
    printf '  %-28s %s\n' "$var" "${!var}"
  done
  cat <<EOF
Derived:
  state directory              $STATE_DIR
  deploy.env                   $([[ -f "$ROOT/deploy.env" ]] && echo "$ROOT/deploy.env" || echo "(none)")
  server binary                $BIN
  node config                  $CONFIG
  console build                $CONSOLE_DIST
  seed data                    $SEED_JSON
  containers                   $OIDC_CONTAINER, $PG_CONTAINER (volume $PG_VOLUME)
  primary                      $(node_s3 primary)  $(node_admin primary)/console/
  archive                      $(node_s3 archive)  $(node_admin archive)/console/
  OIDC issuer                  $OIDC_ISSUER
  cluster                      $(node_s3 c1) $(node_s3 c2) $(node_s3 c3)
  PostgreSQL                   postgres://postgres:***@127.0.0.1:$DEPLOY_PORT_PG/$PG_DB
  admin token, root secrets    *** (see ./deploy.sh status)
EOF
}

# ==== demo data: seed.json ======================================================
#
# seed.json is the only source of demo data. Its "content" lists the files to
# generate (text, logs, invoices, images and video through ffmpeg, random
# archives, the deliberately corrupt avatar) and its "steps" what to create
# through the public APIs (S3 and JTP with curl SigV4 or aws-cli in Docker,
# admin API with the admin token). Everything seed creates is recorded in the
# ledger $DEPLOY_STATE_DIR/seed/<component>/ledger; unseed walks seed.json
# backwards and deletes what the ledger says seed created.

seed_component_arg() {
  local c=${1:-stand}
  case "$c" in
    stand | cluster) echo "$c" ;;
    *) usage_error "unknown seed component '$c' (stand, cluster)" ;;
  esac
}

seed_log() { printf '%s[seed]%s %s\n' "$C_B" "$C_0" "$*"; }

# Paths and endpoints of the component being seeded.
seed_init() { # seed_init COMPONENT
  SEED_COMP=$1
  SEED_DIR="$STATE_DIR/seed/$SEED_COMP"
  WORK="$SEED_DIR/work"
  CONTENT="$SEED_DIR/content"
  DONE="$SEED_DIR/done"
  LEDGER="$SEED_DIR/ledger"
  KEYS_FILE="$SEED_DIR/keys.json"
  OBJECTS="$SEED_DIR/objects"
  CREDS_FILE="$SEED_DIR/credentials.txt"
  if [[ "$SEED_COMP" == stand ]]; then
    MAIN=primary
  else
    MAIN=c1
  fi
  S3=$(node_s3 "$MAIN")
  ADMIN=$(node_admin "$MAIN")
  ROOT_KEY=$(node_key "$MAIN")
  ROOT_SECRET=$(node_secret "$MAIN")
  mkdir -p "$WORK" "$DONE" "$STATE_DIR/logs"
  [[ -f "$KEYS_FILE" ]] || echo '{}' >"$KEYS_FILE"
  touch "$LEDGER"
  TMP=$(mktemp -d "$WORK/tmp.XXXXXX")
  trap 'rm -rf "$TMP"' EXIT
}

# ---- ledger: kind<TAB>node<TAB>name<TAB>value -------------------------------------

ledger_add() {
  ledger_del "$1" "$2" "$3"
  printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "${4-}" >>"$LEDGER"
}
ledger_get() { awk -F'\t' -v k="$1" -v n="$2" -v i="$3" '$1 == k && $2 == n && $3 == i { print $4; f = 1 } END { exit !f }' "$LEDGER"; }
ledger_has() { ledger_get "$@" >/dev/null; }
# Objects seed wrote: node<TAB>bucket<TAB>key (or prefix<TAB>"prefix" for what
# a seeded backend writes). Unseed deletes these and nothing else in a bucket.
seed_object() { printf '%s\t%s\t%s\t\n' "$1" "$2" "$3" >>"$OBJECTS"; }
seed_prefix() { printf '%s\t%s\t%s\tprefix\n' "$1" "$2" "$3" >>"$OBJECTS"; }

ledger_del() {
  [[ -f "$LEDGER" ]] || return 0
  awk -F'\t' -v k="$1" -v n="$2" -v i="$3" '!($1 == k && $2 == n && $3 == i)' "$LEDGER" >"$LEDGER.tmp" && mv "$LEDGER.tmp" "$LEDGER"
}

# ---- HTTP helpers ---------------------------------------------------------------------

# api METHOD PATH [JSON]: admin API call on the main node (API_BASE overrides);
# sets API_STATUS and API_BODY.
api() {
  local method=$1 path=$2 body=${3-} args
  args=(-sS -X "$method" -H "Authorization: Bearer $ADMIN_TOKEN" -o "$TMP/api" -w '%{http_code}')
  [[ -n "$body" ]] && args+=(-H 'content-type: application/json' --data-binary "$body")
  API_STATUS=$(curl "${args[@]}" "${API_BASE:-$ADMIN}$path")
  API_BODY=$(<"$TMP/api")
}

# api_ok METHOD PATH [JSON] [ACCEPTED_STATUS...]: like api, dies unless 2xx or accepted.
api_ok() {
  local method=$1 path=$2 body=${3-}
  shift 3 2>/dev/null || shift $#
  api "$method" "$path" "$body"
  [[ "$API_STATUS" == 2* ]] && return 0
  local accepted
  for accepted in "$@"; do
    [[ "$API_STATUS" == "$accepted" ]] && return 0
  done
  die "$method $path -> $API_STATUS $API_BODY"
}

# s3 KEY SECRET METHOD PATH [curl args...]: a SigV4-signed S3/JTP request on the
# main node (S3_BASE overrides); prints the HTTP status, the body goes to $TMP/s3.
s3() {
  local key=$1 secret=$2 method=$3 path=$4
  shift 4
  curl -sS -X "$method" --aws-sigv4 "aws:amz:$REGION:s3" --user "$key:$secret" \
    -o "$TMP/s3" -w '%{http_code}' "$@" "${S3_BASE:-$S3}$path"
}

# s3_node NODE METHOD PATH [curl args...]: the same with the node's root key.
s3_node() {
  local node=$1
  shift
  S3_BASE=$(node_s3 "$node") s3 "$(node_key "$node")" "$(node_secret "$node")" "$@"
}

# jtp METHOD PATH [JSON]: a JTP call with the root key; prints the body.
jtp() {
  local method=$1 path=$2 body=${3-} status args=()
  [[ -n "$body" ]] && args=(-H 'content-type: application/json' --data-binary "$body")
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" "$method" "$path" "${args[@]}")
  [[ "$status" == 2* ]] || die "JTP $method $path -> $status $(<"$TMP/s3")"
  cat "$TMP/s3"
}

uri_path() { jq -rn --arg p "$1" '$p | split("/") | map(@uri) | join("/")'; }

content_type() {
  case "$1" in
    *.md) echo "text/markdown; charset=utf-8" ;;
    *.txt | *.log) echo "text/plain; charset=utf-8" ;;
    *.csv) echo "text/csv; charset=utf-8" ;;
    *.json) echo "application/json" ;;
    *.html) echo "text/html; charset=utf-8" ;;
    *.css) echo "text/css" ;;
    *.js) echo "text/javascript" ;;
    *.svg) echo "image/svg+xml" ;;
    *.png) echo "image/png" ;;
    *.jpg | *.jpeg) echo "image/jpeg" ;;
    *.mp4) echo "video/mp4" ;;
    *.mov) echo "video/quicktime" ;;
    *.gz) echo "application/gzip" ;;
    *.tar) echo "application/x-tar" ;;
    *.sql) echo "application/sql" ;;
    *.pdf) echo "application/pdf" ;;
    *) echo "application/octet-stream" ;;
  esac
}

# aws_node NODE ARGS...: aws-cli in Docker against a node (root key, host
# network, /work = $WORK, /content = the generated content).
aws_docker() { # aws_docker NODE DOCKER_ARGS... -- AWS_ARGS...
  local node=$1 opts=()
  shift
  while [[ "$1" != -- ]]; do
    opts+=("$1")
    shift
  done
  shift
  [[ -d "$CONTENT" ]] && opts+=(-v "$CONTENT:/content:ro")
  docker run --rm --network host --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -e AWS_ACCESS_KEY_ID="$(node_key "$node")" -e AWS_SECRET_ACCESS_KEY="$(node_secret "$node")" \
    -e AWS_DEFAULT_REGION="$REGION" -e AWS_PAGER= -e AWS_ENDPOINT_URL="$(node_s3 "$node")" \
    -v "$WORK:/work" -w /work "${opts[@]}" "$AWS_IMAGE" "$@"
}
aws_node() {
  local node=$1
  shift
  aws_docker "$node" -- "$@"
}
# aws_node_script NODE FILE: a bash script of aws commands in one container.
aws_node_script() {
  aws_docker "$1" --entrypoint bash -- -euo pipefail "/work/${2#"$WORK/"}"
}

key_field() { jq -r --arg n "$1" --arg f "$2" '.[$n][$f] // empty' "$KEYS_FILE"; }

wait_for() { # wait_for SECONDS DESCRIPTION FUNCTION
  local timeout=$1 what=$2 fn=$3 waited=0
  until "$fn"; do
    ((waited >= timeout)) && {
      warn "$what: still not done after ${timeout}s, moving on"
      return 0
    }
    sleep 3
    waited=$((waited + 3))
  done
}

# Replaces "@key:NAME" strings with the access key id of the seeded key NAME.
resolve_refs() {
  jq -c --slurpfile k "$KEYS_FILE" 'walk(if type == "string" and startswith("@key:")
    then (ltrimstr("@key:") as $n | $k[0][$n].accessKeyId // error("seed.json refers to unknown key " + $n)) else . end)' <<<"$1"
}

# ---- content generation -----------------------------------------------------------------

seed_content() {
  local hash
  hash=$(jq -c --arg c "$SEED_COMP" '[.lists, .[$c].content]' "$SEED_JSON" | sha256sum | cut -c1-16)
  if [[ -f "$CONTENT/.seed-hash" && "$(<"$CONTENT/.seed-hash")" == "$hash" ]]; then
    seed_log "content is up to date ($CONTENT)"
    return
  fi
  seed_log "generating content from seed.json into $CONTENT"
  rm -rf "$CONTENT"
  mkdir -p "$CONTENT"
  python3 - "$SEED_JSON" "$SEED_COMP" "$CONTENT" <<'PY'
import gzip, ipaddress, json, os, random, re, subprocess, sys
from datetime import date, timedelta

seed = json.load(open(sys.argv[1], encoding="utf-8"))
comp, root = sys.argv[2], sys.argv[3]
lists = seed.get("lists", {})
rnd = random.Random(2026)
nets = [ipaddress.ip_network(n) for n in lists.get("docNetworks", ["192.0.2.0/24"])]

def doc_ip():
    net = rnd.choice(nets)
    return str(net[rnd.randint(1, net.num_addresses - 2)])

def wchoice(*pairs):
    return rnd.choices(pairs[0::2], pairs[1::2])[0]

def plus_days(day, n):
    return (date.fromisoformat(day) + timedelta(days=n)).isoformat()

ENV = {"randint": rnd.randint, "uniform": rnd.uniform, "random": rnd.random, "choice": rnd.choice,
       "sample": rnd.sample, "wchoice": wchoice, "fmt": format, "plus_days": plus_days, "doc_ip": doc_ip,
       "lists": lists, "round": round, "str": str, "int": int, "len": len, "range": range}
TOKEN = re.compile(r"\$\{([^{}]*)\}")

def ev(expr, scope):
    return eval(expr, {"__builtins__": {}}, {**ENV, **scope})

def render(template, scope):
    return TOKEN.sub(lambda m: str(ev(m.group(1), scope)), template)

def value(t, scope):
    if isinstance(t, str):
        return ev(t[1:], scope) if t.startswith("=") else render(t, scope)
    if isinstance(t, dict):
        return {k: value(x, scope) for k, x in t.items()}
    if isinstance(t, list):
        return [value(x, scope) for x in t]
    return t

def count_of(spec, scope):
    c = spec.get("count", 1)
    if isinstance(c, list):
        return rnd.randint(c[0], c[1])
    return int(value(c, scope)) if isinstance(c, str) else c

def items(spec):
    if "items" in spec:
        return list(enumerate(spec["items"]))
    if "range" in spec:
        a, b = spec["range"]
        return list(enumerate(range(a, b + 1, spec.get("step", 1))))
    return [(0, None)]

def write(path, data):
    full = os.path.join(root, path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    if isinstance(data, bytes):
        with open(full, "wb") as f:
            f.write(data)
    else:
        with open(full, "w", encoding="utf-8") as f:
            f.write(data)
    return full

def pdf(lines):
    # Helvetica covers Latin-1 only: other characters become "?".
    lines = [l.encode("latin-1", "replace").decode("latin-1") for l in lines]
    esc = lambda s: s.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
    stream = "BT /F1 12 Tf 72 740 Td 18 TL " + " ".join(f"({esc(l)}) Tj T*" for l in lines) + " ET"
    objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            f"<< /Length {len(stream)} >>\nstream\n{stream}\nendstream",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    out, offsets = "%PDF-1.4\n", []
    for n, body in enumerate(objs, 1):
        offsets.append(len(out.encode("latin-1")))
        out += f"{n} 0 obj\n{body}\nendobj\n"
    xref = len(out.encode("latin-1"))
    out += f"xref\n0 {len(objs) + 1}\n0000000000 65535 f \n" + "".join(f"{o:010d} 00000 n \n" for o in offsets)
    out += f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    return out.encode("latin-1", "replace")

def invoices(spec):
    seller, customers = spec["seller"], spec["customers"]
    y0, m0 = map(int, spec["from"].split("-"))
    y1, m1 = map(int, spec["to"].split("-"))
    number = 1000
    months = [(y, m) for y in range(y0, y1 + 1) for m in range(1, 13) if (y0, m0) <= (y, m) <= (y1, m1)]
    for year, month in months:
        rows = ["invoice,date,customer,currency,total,status"]
        recent = f"{year}-{month:02d}" >= spec["recentFrom"]
        weights = spec["recentStatusWeights" if recent else "statusWeights"]
        for _ in range(rnd.randint(*spec["perMonth"])):
            number += 1
            c = rnd.choice(customers)
            lang = c.get("lang", "en")
            issued = date(year, month, rnd.randint(1, 26))
            lines = []
            for item in rnd.sample(spec["items"][lang], rnd.randint(1, 3)):
                q = item["quantity"] if item["quantity"] > 1 else rnd.randint(1, 3)
                lines.append({"description": item["description"], "quantity": q, "unitPrice": item["unitPrice"],
                              "amount": round(q * item["unitPrice"], 2)})
            total = round(sum(l["amount"] for l in lines), 2)
            status = rnd.choices(list(weights), list(weights.values()))[0]
            customer = {k: c[k] for k in ("name", "country", "vatId", "email", "phone") if k in c}
            doc = {"invoiceNumber": f"INV-{year}-{number}", "issueDate": issued.isoformat(),
                   "dueDate": (issued + timedelta(days=spec["dueDays"])).isoformat(), "seller": seller,
                   "customer": customer, "currency": c["currency"], "lines": lines, "total": total,
                   "status": status, "notes": spec["notes"][lang]}
            if status == "paid":
                doc["paidOn"] = (issued + timedelta(days=rnd.randint(*spec["paymentDays"]))).isoformat()
            write(f"{spec['dir']}/{year}/{month:02d}/{doc['invoiceNumber']}.json", json.dumps(doc, ensure_ascii=False, indent=2))
            rows.append(",".join([doc["invoiceNumber"], doc["issueDate"], '"' + c["name"] + '"', c["currency"], str(total), status]))
        for cn in spec.get("creditNotes", []):
            if cn["month"] == f"{year}-{month:02d}":
                number += 1
                c = customers[cn["customer"]]
                doc = {"invoiceNumber": f"CN-{year}-{number}", "kind": "credit-note", "corrects": f"INV-{year}-{number - 3}",
                       "issueDate": f"{year}-{month:02d}-{cn['day']:02d}", "seller": seller,
                       "customer": {k: c[k] for k in ("name", "country", "vatId", "email") if k in c},
                       "currency": c["currency"],
                       "lines": [{"description": cn["description"], "quantity": 1, "unitPrice": cn["amount"], "amount": cn["amount"]}],
                       "total": cn["amount"], "status": "applied"}
                write(f"{spec['dir']}/{year}/{month:02d}/{doc['invoiceNumber']}.json", json.dumps(doc, ensure_ascii=False, indent=2))
                rows.append(",".join([doc["invoiceNumber"], doc["issueDate"], '"' + c["name"] + '"', c["currency"], str(cn["amount"]), "applied"]))
        write(f"{spec['dir']}/{year}/{month:02d}/ledger-{year}-{month:02d}.csv", "\n".join(rows) + "\n")

for spec in seed[comp].get("content", []):
    kind = spec["kind"]
    if kind == "invoices":
        invoices(spec)
        continue
    for i, v in items(spec):
        scope = {"v": v, "i": i}
        path = render(spec["path"], scope)
        if kind == "text":
            write(path, spec["text"] * spec.get("repeat", 1))
        elif kind == "each":
            template = spec["templates"][v["template"]] if "templates" in spec else spec["template"]
            write(path, render(template, scope))
        elif kind == "lines":
            out = [spec["header"]] if "header" in spec else []
            out += [render(spec["line"], {**scope, "n": n}) for n in range(count_of(spec, scope))]
            write(path, "\n".join(out) + "\n")
        elif kind == "json-records":
            records = [value(spec["record"], {**scope, "n": n}) for n in range(count_of(spec, scope))]
            write(path, json.dumps({spec.get("wrap", "records"): records}, ensure_ascii=False, indent=1))
        elif kind == "pdf":
            write(path, pdf(spec["lines"]))
        elif kind == "empty":
            write(path, b"")
        elif kind == "random":
            data = os.urandom(spec["bytes"])
            write(path, gzip.compress(data, 1) if spec.get("gzip") else data)
        elif kind == "ffmpeg":
            full = write(path, b"")
            cmd = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y"]
            for source in spec["inputs"]:
                cmd += ["-f", "lavfi", "-i", render(source, scope)]
            subprocess.run(cmd + spec.get("args", []) + [full], check=True)
        else:
            sys.exit(f"seed.json: unknown content kind {kind}")
PY
  echo "$hash" >"$CONTENT/.seed-hash"
  seed_log "content: $(find "$CONTENT" -type f ! -name .seed-hash | wc -l) files, $(du -sh "$CONTENT" | cut -f1)"
}

# ---- steps --------------------------------------------------------------------------------

step_bucket() {
  local node name status
  node=$(jq -r '.node // "main"' <<<"$1")
  [[ "$node" == main ]] && node=$MAIN
  name=$(jq -r .name <<<"$1")
  status=$(s3_node "$node" PUT "/$name")
  case "$status" in
    200)
      ledger_add bucket "$node" "$name"
      seed_log "created bucket $name on $node"
      ;;
    409)
      ledger_has bucket "$node" "$name" ||
        die "bucket $name exists on $node but was not created by seed; seed does not mix demo data into it (remove it, or use another stand: DEPLOY_NAME/DEPLOY_STATE_DIR/ports)"
      ;;
    *) die "CreateBucket $name on $node -> $status $(<"$TMP/s3")" ;;
  esac
}

step_put() {
  local node bucket key status
  node=$(jq -r '.node // "main"' <<<"$1")
  [[ "$node" == main ]] && node=$MAIN
  bucket=$(jq -r .bucket <<<"$1")
  key=$(jq -r .key <<<"$1")
  jq -j .text <<<"$1" >"$TMP/put"
  status=$(s3_node "$node" PUT "/$bucket/$(uri_path "$key")" -T "$TMP/put" \
    -H "content-type: $(jq -r '.contentType // "application/octet-stream"' <<<"$1")")
  [[ "$status" == 200 ]] || die "PUT $bucket/$key on $node -> $status $(<"$TMP/s3")"
  seed_object "$node" "$bucket" "$key"
}

step_backend() {
  local name node
  name=$(jq -r .name <<<"$1")
  node=$(jq -r .node <<<"$1")
  api GET /admin/v1/backends
  if jq -e --arg n "$name" '.backends[] | select(.name == $n)' <<<"$API_BODY" >/dev/null; then
    ledger_has backend "$MAIN" "$name" || warn "backend $name exists and was not created by seed; using it as is"
  else
    api_ok POST /admin/v1/backends "$(jq -c --arg e "$(node_s3 "$node")" --arg k "$(node_key "$node")" --arg s "$(node_secret "$node")" \
      '{name, kind, endpoint: $e, region, bucket, prefix, pathStyle: true, accessKey: $k, secretKey: $s, jurisdiction, skipCheck: false}' <<<"$1")"
    ledger_add backend "$MAIN" "$name"
    seed_prefix "$node" "$(jq -r .bucket <<<"$1")" "$(jq -r '.prefix // ""' <<<"$1")"
    seed_log "registered backend $name ($(node_s3 "$node"), bucket $(jq -r .bucket <<<"$1"))"
  fi
  api_ok POST "/admin/v1/backends/$name/check"
}

step_access_key() {
  local name id
  name=$(jq -r .name <<<"$1")
  id=$(key_field "$name" accessKeyId)
  if [[ -n "$id" ]]; then
    api GET /admin/v1/access-keys
    jq -e --arg id "$id" '.accessKeys[] | select(.accessKeyId == $id)' <<<"$API_BODY" >/dev/null && return
  fi
  api_ok POST /admin/v1/access-keys "$(jq -c '{role, description} + (if .bucketScope then {bucketScope} else {} end)' <<<"$1")"
  jq --arg n "$name" --argjson k "$(jq -c '{accessKeyId, secretAccessKey, role}' <<<"$API_BODY")" \
    --arg d "$(jq -r .description <<<"$1")" '.[$n] = ($k + {description: $d})' "$KEYS_FILE" >"$TMP/keys" && mv "$TMP/keys" "$KEYS_FILE"
  id=$(key_field "$name" accessKeyId)
  ledger_add key "$MAIN" "$name" "$id"
  if [[ "$(jq -r '.disabled // false' <<<"$1")" == true ]]; then
    api_ok PATCH "/admin/v1/access-keys/$id" '{"status":"disabled"}'
  fi
  seed_log "access key $name: $id ($(jq -r .role <<<"$1"))"
}

step_role() {
  local name doc
  name=$(jq -r .name <<<"$1")
  doc=$(jq -c '{description, permissions}' <<<"$1")
  api GET "/admin/v1/roles/$name"
  if [[ "$API_STATUS" == 200 ]]; then
    if ledger_has role "$MAIN" "$name"; then
      api_ok PUT "/admin/v1/roles/$name" "$doc"
    else
      warn "role $name exists and was not created by seed; left as is"
    fi
  else
    api_ok POST /admin/v1/roles "$(jq -c --arg n "$name" '. + {name: $n}' <<<"$doc")"
    ledger_add role "$MAIN" "$name"
  fi
}

step_user() {
  local user password
  user=$(jq -r .username <<<"$1")
  password=$(jq -r --arg c "$SEED_COMP" '.[$c].users.password' "$SEED_JSON")
  api POST /admin/v1/users "$(jq -c --arg p "$password" '{username, displayName, password: $p, roles}' <<<"$1")"
  if [[ "$API_STATUS" == 2* ]]; then
    ledger_add user "$MAIN" "$user"
  elif [[ "$API_STATUS" == 409 ]]; then
    ledger_has user "$MAIN" "$user" || {
      warn "console user $user exists and was not created by seed; left as is"
      return
    }
  else
    die "POST /admin/v1/users ($user) -> $API_STATUS $API_BODY"
  fi
  [[ "$(jq -r '.disabled // false' <<<"$1")" == true ]] && api_ok PATCH "/admin/v1/users/$user" '{"disabled":true}'
  return 0
}

step_binding() {
  local role kind id
  role=$(jq -r .role <<<"$1")
  kind=$(jq -r .principalKind <<<"$1")
  id=$(jq -r .principalId <<<"$1")
  api_ok GET "/admin/v1/bindings?role=$role&principalKind=$kind&principalId=$id"
  jq -e '.bindings | length > 0' <<<"$API_BODY" >/dev/null && return
  api_ok POST /admin/v1/bindings "$(jq -c '{role, principalKind, principalId}' <<<"$1")"
  ledger_add binding "$MAIN" "$role|$kind|$id" "$(jq -r '.id // .binding.id // empty' <<<"$API_BODY")"
}

step_bucket_config() {
  local bucket script="$WORK/bucket-config.sh" field
  bucket=$(jq -r .bucket <<<"$1")
  ledger_has bucket "$MAIN" "$bucket" || die "bucket-config: bucket $bucket was not created by seed"
  : >"$script"
  if jq -e .versioning <<<"$1" >/dev/null; then
    echo "aws s3api put-bucket-versioning --bucket $bucket --versioning-configuration Status=$(jq -r .versioning <<<"$1")" >>"$script"
  fi
  for field in cors policy lifecycle; do
    jq -e ".$field" <<<"$1" >/dev/null || continue
    jq ".$field" <<<"$1" >"$WORK/$bucket-$field.json"
    case "$field" in
      cors) echo "aws s3api put-bucket-cors --bucket $bucket --cors-configuration file://$bucket-cors.json" ;;
      policy) echo "aws s3api put-bucket-policy --bucket $bucket --policy file://$bucket-policy.json" ;;
      lifecycle) echo "aws s3api put-bucket-lifecycle-configuration --bucket $bucket --lifecycle-configuration file://$bucket-lifecycle.json" ;;
    esac >>"$script"
  done
  aws_node_script "$MAIN" "$script"
  seed_log "bucket $bucket: $(jq -r '[keys[] | select(. == "versioning" or . == "cors" or . == "policy" or . == "lifecycle")] | join(", ")' <<<"$1")"
}

step_intent() {
  local name prior=none
  name=$(jq -r .name <<<"$1")
  if ! ledger_has intent "$MAIN" "$name"; then
    # What unseed restores: the policy in force before seed (built-in or custom).
    api GET "/admin/v1/intents/$name"
    if [[ "$API_STATUS" == 200 ]]; then
      prior=$(jq -c '.current.policy // empty' <<<"$API_BODY" | base64 -w0)
      [[ -n "$prior" ]] || prior=none
    fi
  fi
  api_ok PUT "/admin/v1/intents/$name" "$(jq -c .policy <<<"$1")"
  ledger_has intent "$MAIN" "$name" || ledger_add intent "$MAIN" "$name" "$prior"
  seed_log "intent policy $name: version $(jq -r '.version // "?"' <<<"$API_BODY")"
}

# Headers of one upload (one per line).
upload_headers() { # upload_headers STEP FILE REL
  local step=$1 file=$2 rel=$3 input=(-n) tags meta
  [[ "$file" == *.json ]] && input=("$file")
  echo "content-type: $(content_type "$file")"
  tags=$(jq -c '.tags // {}' <<<"$step")
  meta=$(jq -c '.metadata // {}' <<<"$step")
  if jq -e .tagsJq <<<"$step" >/dev/null; then
    tags=$(jq -c --argjson t "$tags" --arg path "$rel" "\$t + ($(jq -r .tagsJq <<<"$step"))" "${input[@]}")
  fi
  if jq -e .metadataJq <<<"$step" >/dev/null; then
    meta=$(jq -c --argjson m "$meta" --arg path "$rel" "\$m + ($(jq -r .metadataJq <<<"$step"))" "${input[@]}")
  fi
  jq -r 'to_entries[] | "x-amz-meta-\(.key): \(.value)"' <<<"$meta"
  jq -r 'if length > 0 then "x-amz-tagging: " + (to_entries | map("\(.key | @uri)=\(.value | tostring | @uri)") | join("&")) else empty end' <<<"$tags"
  jq -r '(if .storageClass then "x-amz-storage-class: \(.storageClass)" else empty end),
    (if .intent then "x-jafari-intent: \(.intent)" else empty end),
    (if .cacheControl then "cache-control: \(.cacheControl)" else empty end)' <<<"$step"
}

step_upload() {
  local bucket source prefix key match files=() f rel object headers=() h args status n=0
  bucket=$(jq -r .bucket <<<"$1")
  source=$(jq -r .source <<<"$1")
  ledger_has bucket "$MAIN" "$bucket" || die "upload: bucket $bucket was not created by seed"
  if [[ -f "$CONTENT/$source" ]]; then
    files=("$CONTENT/$source")
  else
    [[ -d "$CONTENT/$source" ]] || die "seed.json: upload source $source not found in the generated content"
    match=$(jq -r '.match // "*"' <<<"$1")
    mapfile -t files < <(find "$CONTENT/$source" -type f -name "$match" | LC_ALL=C sort)
  fi
  prefix=$(jq -r '.prefix // ""' <<<"$1")
  for f in "${files[@]}"; do
    if [[ -f "$CONTENT/$source" ]]; then
      rel=$(basename "$f")
      object=$(jq -r .key <<<"$1")
    else
      rel=${f#"$CONTENT/${source%/}/"}
      object="$prefix$rel"
    fi
    mapfile -t headers < <(upload_headers "$1" "$f" "$rel")
    args=()
    for h in "${headers[@]}"; do args+=(-H "$h"); done
    status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" PUT "/$bucket/$(uri_path "$object")" -T "$f" "${args[@]}")
    [[ "$status" == 200 ]] || die "PUT $bucket/$object -> $status $(<"$TMP/s3")"
    seed_object "$MAIN" "$bucket" "$object"
    n=$((n + 1))
  done
  seed_log "uploaded $n object(s) to $bucket${prefix:+/$prefix}"
}

step_delete() {
  local bucket key status
  bucket=$(jq -r .bucket <<<"$1")
  key=$(jq -r .key <<<"$1")
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" DELETE "/$bucket/$(uri_path "$key")")
  [[ "$status" == 204 ]] || die "DeleteObject $bucket/$key -> $status"
  seed_log "deleted $bucket/$key (delete marker)"
}

step_multipart() {
  local script="$WORK/multipart.sh" b k copy src meta akey abytes
  b=$(jq -r .bucket <<<"$1")
  k=$(jq -r .key <<<"$1")
  copy=$(jq -r .copyTo <<<"$1")
  src=$(jq -r .source <<<"$1")
  meta=$(jq -r '.metadata // {} | to_entries | map("\(.key)=\(.value)") | join(",")' <<<"$1")
  akey=$(jq -r .abandon.key <<<"$1")
  abytes=$(jq -r .abandon.bytes <<<"$1")
  cat >"$script" <<EOF
b='$b'; k='$k'; copy='$copy'; src='/content/$src'
aws s3 cp --only-show-errors "\$src" "s3://\$b/\$k" --metadata '$meta'
# UploadPartCopy: a copy assembled from two ranges of the object above.
size=\$(stat -c %s "\$src"); half=\$((size / 2))
id=\$(aws s3api create-multipart-upload --bucket "\$b" --key "\$copy" --query UploadId --output text)
e1=\$(aws s3api upload-part-copy --bucket "\$b" --key "\$copy" --upload-id "\$id" --part-number 1 --copy-source "\$b/\$k" \
  --copy-source-range "bytes=0-\$((half - 1))" --query CopyPartResult.ETag --output text)
e2=\$(aws s3api upload-part-copy --bucket "\$b" --key "\$copy" --upload-id "\$id" --part-number 2 --copy-source "\$b/\$k" \
  --copy-source-range "bytes=\$half-\$((size - 1))" --query CopyPartResult.ETag --output text)
aws s3api complete-multipart-upload --bucket "\$b" --key "\$copy" --upload-id "\$id" \
  --multipart-upload "{\"Parts\":[{\"ETag\":\$e1,\"PartNumber\":1},{\"ETag\":\$e2,\"PartNumber\":2}]}" >/dev/null
# An upload that is never completed (lifecycle aborts such uploads).
head -c $abytes "\$src" >/tmp/part1
id=\$(aws s3api create-multipart-upload --bucket "\$b" --key '$akey' --query UploadId --output text)
aws s3api upload-part --bucket "\$b" --key '$akey' --upload-id "\$id" --part-number 1 --body /tmp/part1 >/dev/null
EOF
  seed_object "$MAIN" "$b" "$k"
  seed_object "$MAIN" "$b" "$copy"
  seed_object "$MAIN" "$b" "$akey"
  aws_node_script "$MAIN" "$script"
  seed_log "multipart upload of $k, UploadPartCopy into $copy, an unfinished upload of $akey"
}

step_kek_rotate() {
  api_ok POST /admin/v1/encryption/rotate
  seed_log "KEK rotated: $(jq -c . <<<"$API_BODY")"
}

step_relations() {
  local row
  while IFS= read -r row; do
    jtp PUT "/jtp/v1/relations/$(jq -r '.[0]' <<<"$row")/$(uri_path "$(jq -r '.[1]' <<<"$row")")" \
      "$(jq -c '{relation: .[2], target: {bucket: .[3], key: .[4]}, metadata: {seededBy: "deploy.sh seed"}}' <<<"$row")" >/dev/null
  done < <(jq -c '.items[]' <<<"$1")
  seed_log "$(jq '.items | length' <<<"$1") object relations"
}

# Delta and resumable uploads through the JavaScript SDK (sdks/js).
step_jtp() {
  use_node
  if [[ ! -d "$ROOT/sdks/js/node_modules/@noble/hashes" ]]; then
    seed_log "installing the JavaScript SDK's dependency (sdks/js)"
    npm ci --prefix "$ROOT/sdks/js" --no-audit --no-fund --loglevel=error >/dev/null
  fi
  SEED_STEP=$1 SEED_ENDPOINT=$S3 SEED_KEY=$ROOT_KEY SEED_SECRET=$ROOT_SECRET \
    node --input-type=module -e "$(
      cat <<'JS'
const { JafariClient } = await import(process.argv[1] + '/sdks/js/src/index.js');
const step = JSON.parse(process.env.SEED_STEP);
const jafari = new JafariClient({ endpoint: process.env.SEED_ENDPOINT, accessKey: process.env.SEED_KEY, secretKey: process.env.SEED_SECRET });
const d = step.delta;
let seed = 42;
const rand = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const rows = ['timestamp,device,temperature,humidity,battery'];
for (let i = 0; i < d.rows; i++) {
  rows.push(`2025-11-${String(1 + (i % 28)).padStart(2, '0')}T${String(i % 24).padStart(2, '0')}:00:00Z,dev-${i % 97},${(18 + rand() * 9).toFixed(2)},${(30 + rand() * 40).toFixed(1)},${(rand() * 100).toFixed(0)}`);
}
const enc = new TextEncoder();
const v1 = enc.encode(rows.join('\n') + '\n');
rows.splice(d.insertAt, 0, d.insertRow);
const v2 = enc.encode(rows.join('\n') + '\n');
const show = (label, r) => console.log(`[seed] ${label}: sent ${r.uploadedChunks}/${r.chunks} chunks, ${r.uploadedBytes} bytes`);
const opts = { contentType: 'text/csv', metadata: d.metadata };
show('delta v1', await jafari.uploadDelta(d.bucket, d.key, v1, opts));
show('delta v2 (one inserted row)', await jafari.uploadDelta(d.bucket, d.key, v2, opts));
show(`delta copy into ${d.copyBucket} (dedup)`, await jafari.uploadDelta(d.copyBucket, d.key, v2, { contentType: 'text/csv' }));
const back = await jafari.downloadDelta(d.bucket, d.key, v1);
console.log(`[seed] delta download: fetched ${back.fetchedBytes} bytes, reused ${back.reusedBytes}`);
const r = step.resumable;
const video = new Uint8Array(r.bytes);
for (let i = 0; i < video.length; i++) video[i] = (i * 31 + (i >> 12)) & 0xff;
const up = await jafari.resumable(r.bucket, r.key, { contentType: r.contentType });
await up.part(1, video.subarray(0, up.partSize));
const resumed = jafari.resume(up.id, up.partSize);
console.log('[seed] resumable: received parts before resume', await resumed.received());
const done = await resumed.upload(video);
console.log(`[seed] resumable: completed ${done.key} (${done.size} bytes)`);
const a = step.abandoned;
const stale = await jafari.resumable(a.bucket, a.key, { contentType: 'application/octet-stream' });
await stale.part(1, video.subarray(0, a.bytes));
console.log('[seed] resumable: left session', stale.id, 'open');
JS
    )" "$ROOT"
  local bk
  while IFS=$'\t' read -r -a bk; do
    seed_object "$MAIN" "${bk[0]}" "${bk[1]}"
  done < <(jq -r '[.delta.bucket, .delta.key], [.delta.copyBucket, .delta.key], [.resumable.bucket, .resumable.key],
    [.abandoned.bucket, .abandoned.key] | @tsv' <<<"$1")
}

step_quota() {
  local bucket objects bytes
  bucket=$(jq -r .bucket <<<"$1")
  if jq -e .headroom <<<"$1" >/dev/null; then
    api_ok GET /admin/v1/usage
    objects=$(jq --arg b "$bucket" '[.buckets[] | select(.name == $b)][0].objects' <<<"$API_BODY")
    bytes=$(jq --arg b "$bucket" '[.buckets[] | select(.name == $b)][0].bytes' <<<"$API_BODY")
    api_ok PUT "/admin/v1/buckets/$bucket/quota" "$(jq -c --argjson o "$objects" --argjson b "$bytes" \
      '{maxObjects: ($o + .headroom.objects), maxBytes: (($b * (100 + .headroom.bytesPercent) / 100) | floor)}' <<<"$1")"
  else
    api_ok PUT "/admin/v1/buckets/$bucket/quota" "$(jq -c '{maxBytes: (.maxBytes // null), maxObjects: (.maxObjects // null)}' <<<"$1")"
  fi
  seed_log "quota of $bucket: $(jq -c . <<<"$API_BODY" | cut -c1-120)"
}

step_tenant_quota() {
  local tenant prior
  api_ok GET /admin/v1/usage
  tenant=$(jq -r '.tenants[0].id' <<<"$API_BODY")
  if ! ledger_has tenant-quota "$MAIN" "$tenant"; then
    prior=$(jq -c '.tenants[0].quota // null' <<<"$API_BODY" | base64 -w0)
    ledger_add tenant-quota "$MAIN" "$tenant" "$prior"
  fi
  api_ok PUT "/admin/v1/tenants/$tenant/quota" "$(jq -c '{maxBytes, maxObjects}' <<<"$1")"
  seed_log "tenant $tenant quota: $(jq -c '{maxBytes, maxObjects}' <<<"$1")"
}

step_residency() {
  api_ok PUT "/admin/v1/buckets/$(jq -r .bucket <<<"$1")/residency" "$(jq -c '{allowed}' <<<"$1")"
  seed_log "residency of $(jq -r .bucket <<<"$1"): $(jq -c .allowed <<<"$1")"
}

RESTORE_STEP=""
tiered() {
  local key bucket
  bucket=$(jq -r .bucket <<<"$RESTORE_STEP")
  while IFS= read -r key; do
    api GET "/admin/v1/buckets/$bucket/object?key=$key"
    jq -e '[.segments[].locations[].location] | any(startswith("backend:"))' <<<"$API_BODY" >/dev/null 2>&1 || return 1
  done < <(jq -r '.waitTiered[]' <<<"$RESTORE_STEP")
}

step_restore() {
  RESTORE_STEP=$1
  wait_for "$(jq -r '.timeout // 90' <<<"$1")" "tiering to the archive node" tiered
  aws_node "$MAIN" s3api restore-object --bucket "$(jq -r .bucket <<<"$1")" --key "$(jq -r .key <<<"$1")" \
    --restore-request "$(jq -c '{Days: .days, GlacierJobParameters: {Tier: .tier}}' <<<"$1")"
  seed_log "RestoreObject issued for $(jq -r '.bucket + "/" + .key' <<<"$1")"
}

MIGRATION_ID=""
migration_done() {
  api GET "/admin/v1/migrations/$MIGRATION_ID"
  local state
  state=$(jq -r .state <<<"$API_BODY")
  [[ "$state" == completed || "$state" == failed || "$state" == cancelled ]]
}

step_migration() {
  local body
  body=$(jq -c '{bucket, prefix, backend, mode}' <<<"$1")
  if [[ "$(jq -r '.expectRejected // false' <<<"$1")" == true ]]; then
    api POST /admin/v1/migrations "$body"
    seed_log "migration $body (expected to be rejected) -> $API_STATUS $(jq -c '.error // .state // .' <<<"$API_BODY" 2>/dev/null || echo "$API_BODY")"
    return
  fi
  api_ok POST /admin/v1/migrations "$body"
  MIGRATION_ID=$(jq -r .id <<<"$API_BODY")
  seed_log "migration $MIGRATION_ID: $body"
  wait_for "$(jq -r '.timeout // 180' <<<"$1")" "migration $MIGRATION_ID" migration_done
  seed_log "migration: $(jq -c '{state, objects, blobs, bytes, skipped, error}' <<<"$API_BODY")"
}

# No job runs and none is due (an intent's expire job waits for days).
jobs_settled() {
  api GET "/admin/v1/jobs?state=running&limit=1"
  jq -e '.jobs | length == 0' <<<"$API_BODY" >/dev/null 2>&1 || return 1
  api GET "/admin/v1/jobs?state=pending&limit=500"
  jq -e '[.jobs[].notBefore | .[0:19] + "Z" | fromdateiso8601] | all(. > now)' <<<"$API_BODY" >/dev/null 2>&1
}

step_wait_jobs() {
  seed_log "waiting for media jobs"
  wait_for "$(jq -r '.timeout // 240' <<<"$1")" "media jobs" jobs_settled
}

step_maintenance() {
  local at bucket
  at=$(date -u -d "+$(jq -r .dryRunAtDays <<<"$1") days" +%Y-%m-%dT00:00:00Z)
  for bucket in $(jq -r '.dryRunBuckets[]' <<<"$1"); do
    api_ok POST "/admin/v1/buckets/$bucket/lifecycle/run?dryRun=true&at=$at"
    seed_log "lifecycle dry run $bucket at $at: $(jq -c 'del(.actions) + {actions: (.actions | length)}' <<<"$API_BODY" 2>/dev/null || echo "$API_BODY")"
  done
  for bucket in $(jq -r '.runBuckets[]' <<<"$1"); do
    api_ok POST "/admin/v1/buckets/$bucket/lifecycle/run?dryRun=false"
    seed_log "lifecycle run $bucket: $(jq -c 'del(.actions)' <<<"$API_BODY" 2>/dev/null || echo "$API_BODY")"
  done
  if [[ "$(jq -r .reindex <<<"$1")" == true ]]; then
    api_ok POST /admin/v1/search/reindex
    seed_log "search reindex: $(jq -c . <<<"$API_BODY")"
  fi
  if [[ "$(jq -r .reconcile <<<"$1")" == true ]]; then
    api_ok POST /admin/v1/reconcile
    seed_log "reconciliation: $(jq -c . <<<"$API_BODY" | cut -c1-200)"
  fi
  if [[ "$(jq -r .verify <<<"$1")" == true ]]; then
    seed_log "integrity scrub (jafari-storage verify)"
    node_cli "$MAIN" verify 2>&1 | tail -n 5 || warn "verify failed"
  fi
}

step_cache_reads() {
  local round object
  for round in $(seq 1 "$(jq -r '.rounds // 1' <<<"$1")"); do
    while IFS= read -r object; do
      s3 "$ROOT_KEY" "$ROOT_SECRET" GET "/$object" >/dev/null
    done < <(jq -r '.objects[]' <<<"$1")
  done
  : "$round"
  api_ok GET /admin/v1/cache
  seed_log "cache: $(jq -c '{l1: {hits: .l1.hits, misses: .l1.misses}, l2: {hits: .l2.hits, misses: .l2.misses, entries: .l2.entries}}' <<<"$API_BODY")"
}

# Denied and failed requests, so the audit log has every outcome.
step_requests() {
  local item who key secret status args password user
  seed_log "denied and failed requests (audit outcomes)"
  while IFS= read -r item; do
    who=$(jq -r .as <<<"$item")
    args=()
    if jq -e .bytes <<<"$item" >/dev/null; then
      head -c "$(jq -r .bytes <<<"$item")" /dev/urandom >"$TMP/body.bin"
      args=(-T "$TMP/body.bin")
    fi
    case "$who" in
      root) key=$ROOT_KEY secret=$ROOT_SECRET ;;
      wrong-secret) key=$ROOT_KEY secret="wrong-secret-0000000000000000000000000000" ;;
      unknown-key) key=JSUNKNOWNKEY00000000 secret="nope-nope-nope-nope-nope" ;;
      key:*) key=$(key_field "${who#key:}" accessKeyId) secret=$(key_field "${who#key:}" secretAccessKey) ;;
      anonymous) key="" ;;
      *) die "seed.json: unknown requester $who" ;;
    esac
    if [[ -z "$key" ]]; then
      status=$(curl -s -o "$TMP/s3" -w '%{http_code}' -X "$(jq -r .method <<<"$item")" "${args[@]}" "$S3$(jq -r .path <<<"$item")")
    else
      status=$(s3 "$key" "$secret" "$(jq -r .method <<<"$item")" "$(jq -r .path <<<"$item")" "${args[@]}")
    fi
    seed_log "  $(jq -r .label <<<"$item") -> $status $(grep -o '<Code>[^<]*' "$TMP/s3" 2>/dev/null | head -n 1 | cut -c7-)"
  done < <(jq -c '.items[]' <<<"$1")
  password=$(jq -r --arg c "$SEED_COMP" '.[$c].users.password' "$SEED_JSON")
  while IFS= read -r item; do
    user=$(jq -r .username <<<"$item")
    status=$(curl -s -o /dev/null -w '%{http_code}' -X POST -H 'content-type: application/json' \
      -d "$(jq -c --arg p "$password" '{username, password: (.password // $p)}' <<<"$item")" "$ADMIN/admin/v1/auth/login")
    if [[ -n "$(jq -r '.password // empty' <<<"$item")" ]]; then
      seed_log "  console sign-in of $user with a wrong password -> $status"
    fi
  done < <(jq -c '.logins[]?' <<<"$1")
  if [[ "$(jq -r '.adminWrongToken // false' <<<"$1")" == true ]]; then
    status=$(curl -s -o /dev/null -w '%{http_code}' -H 'Authorization: Bearer not-the-admin-token' "$ADMIN/admin/v1/info")
    seed_log "  admin API with a wrong token -> $status"
  fi
}

STS_SUMMARY="(mock OIDC provider not running: no STS session)"
step_sts() {
  curl -fsS -o /dev/null "$OIDC_ISSUER/.well-known/openid-configuration" 2>/dev/null || {
    seed_log "no mock OIDC provider: STS session skipped"
    return 0
  }
  local token xml ak sk st status
  token=$(curl -s "$OIDC_ISSUER/token" -d grant_type=client_credentials -d client_id=ci -d client_secret=ci \
    -d scope=jafari-sts | jq -r .access_token)
  xml=$(curl -s "$S3/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=$(jq -r .role <<<"$1")&RoleSessionName=$(jq -r .sessionName <<<"$1")&DurationSeconds=$(jq -r .durationSeconds <<<"$1")&WebIdentityToken=$token")
  ak=$(sed -n 's:.*<AccessKeyId>\([^<]*\)</AccessKeyId>.*:\1:p' <<<"$xml")
  sk=$(sed -n 's:.*<SecretAccessKey>\([^<]*\)</SecretAccessKey>.*:\1:p' <<<"$xml")
  st=$(sed -n 's:.*<SessionToken>\([^<]*\)</SessionToken>.*:\1:p' <<<"$xml")
  if [[ -z "$ak" ]]; then
    warn "AssumeRoleWithWebIdentity failed: $xml"
    return 0
  fi
  ledger_add sts "$MAIN" "$ak"
  status=$(s3 "$ak" "$sk" GET "$(jq -r .allowedPath <<<"$1")" -H "x-amz-security-token: $st")
  seed_log "STS session $ak (role $(jq -r .role <<<"$1")): $(jq -r .allowedPath <<<"$1") -> $status"
  status=$(s3 "$ak" "$sk" GET "$(jq -r .deniedPath <<<"$1")" -H "x-amz-security-token: $st")
  seed_log "STS session outside its role: $(jq -r .deniedPath <<<"$1") -> $status"
  printf 'AWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\nAWS_SESSION_TOKEN=%s\n' "$ak" "$sk" "$st" >"$SEED_DIR/sts-session.txt"
  STS_SUMMARY="session $ak ($(jq -r .role <<<"$1")), credentials in $SEED_DIR/sts-session.txt"
}

# Reads every object through the other cluster nodes.
step_cross_read() {
  local object node status
  while IFS= read -r object; do
    for node in c2 c3; do
      status=$(S3_BASE=$(node_s3 "$node") s3 "$ROOT_KEY" "$ROOT_SECRET" GET "/$object")
      seed_log "  read $object through $node -> $status"
    done
  done < <(jq -r '.objects[]' <<<"$1")
}

# ---- seed / unseed ------------------------------------------------------------------------

seed_preflight() {
  local tool
  for tool in docker curl jq python3; do
    have "$tool" || die "$tool is required for seeding"
  done
  [[ -f "$SEED_JSON" ]] || die "no $SEED_JSON"
  jq -e --arg c "$SEED_COMP" '.[$c].steps' "$SEED_JSON" >/dev/null || usage_error "seed.json has no data for $SEED_COMP"
  if jq -e --arg c "$SEED_COMP" '[.[$c].content[]? | select(.kind == "ffmpeg")] | length > 0' "$SEED_JSON" >/dev/null; then
    have ffmpeg || die "ffmpeg is required to generate the seed's images and video"
  fi
  curl -fsS -o /dev/null "$ADMIN/health/ready" ||
    die "$MAIN is not running ($ADMIN); start it with ./deploy.sh up $SEED_COMP"
  if [[ "$SEED_COMP" == stand ]]; then
    curl -fsS -o /dev/null "$(node_admin archive)/health/ready" || die "the archive node is not running; ./deploy.sh up stand"
  else
    curl -fsS -o /dev/null "$(node_admin c2)/health/ready" || die "c2 is not running; ./deploy.sh up cluster"
  fi
  docker image inspect "$AWS_IMAGE" >/dev/null 2>&1 || docker pull -q "$AWS_IMAGE" >/dev/null
}

seed_component() {
  seed_init "$1"
  {
    seed_preflight
    seed_content
    local step type id n=0
    while IFS= read -r -u 3 step; do
      type=$(jq -r .type <<<"$step")
      id=$(jq -r '.id // empty' <<<"$step")
      if [[ -n "$id" && -f "$DONE/$id" && "$SEED_FORCE" != 1 ]]; then
        continue
      fi
      step=$(resolve_refs "$step")
      declare -F "step_${type//-/_}" >/dev/null || die "seed.json: unknown step type $type"
      "step_${type//-/_}" "$step"
      [[ -n "$id" ]] && touch "$DONE/$id"
      n=$((n + 1))
    done 3< <(jq -c --arg c "$SEED_COMP" '.[$c].steps[]' "$SEED_JSON")
    seed_log "$n step(s) applied"
    seed_summary
    touch "$SEED_DIR/seeded"
  } 2>&1 | tee -a "$(log_file seed)"
  return "${PIPESTATUS[0]}"
}

seed_summary() {
  local password
  password=$(jq -r --arg c "$SEED_COMP" '.[$c].users.password // empty' "$SEED_JSON")
  {
    if [[ "$SEED_COMP" == stand ]]; then
      echo "console users (password $password unless noted):"
      echo "  $ADMIN_USER       / $ADMIN_PASSWORD   role admin (bootstrap)"
      jq -r '.stand.steps[] | select(.type == "user") | "  \(.username | . + " " * (11 - length)) \(.roles | join(", "))\(if .disabled then ", DISABLED" else "" end)  \(.displayName)"' "$SEED_JSON"
    fi
    echo "access keys (S3 / JTP, region $REGION, path-style):"
    echo "  root            $ROOT_KEY / $ROOT_SECRET   (owner, bootstrap)"
    jq -r 'to_entries[] | "  \(.key | . + " " * (15 - length)) \(.value.accessKeyId) / \(.value.secretAccessKey)   (\(.value.role); \(.value.description))"' "$KEYS_FILE"
  } >"$CREDS_FILE"
  api GET /admin/v1/usage
  echo
  echo "Seeded ($SEED_COMP): console $ADMIN/console/, S3/JTP $S3, admin API $ADMIN/admin/v1 (Bearer $ADMIN_TOKEN)"
  sed 's/^/  /' "$CREDS_FILE"
  echo "  buckets:"
  jq -r '.buckets[] | "    \(.name | . + " " * (16 - length)) \(.objects) objects, \(.bytes) bytes"' <<<"$API_BODY" 2>/dev/null || true
  [[ "$SEED_COMP" == stand ]] && echo "  STS: $STS_SUMMARY"
  echo "  credentials are also in $CREDS_FILE; remove the demo data with ./deploy.sh unseed $SEED_COMP"
}

# unseed_objects NODE BUCKET: deletes every version, delete marker and
# unfinished upload of the keys seed wrote (and under the prefixes a seeded
# backend wrote); objects created by hand stay. Prints how many remain.
unseed_objects() {
  local node=$1 bucket=$2 chunk
  awk -F'\t' -v n="$node" -v b="$bucket" '$1 == n && $2 == b { print $3 "\t" $4 }' "$OBJECTS" 2>/dev/null | sort -u >"$WORK/seeded-keys.tsv"
  for _ in 1 2 3; do
    aws_node "$node" s3api list-object-versions --bucket "$bucket" --output json >"$WORK/versions.json" 2>/dev/null || true
    [[ -s "$WORK/versions.json" ]] || echo '{}' >"$WORK/versions.json"
    rm -f "$WORK"/delete-*
    jq -c --rawfile seeded "$WORK/seeded-keys.tsv" '
      ($seeded | split("\n") | map(select(length > 0) | split("\t"))) as $s
      | ($s | map(select(.[1] == "") | {key: .[0], value: true}) | from_entries) as $keys
      | ($s | map(select(.[1] == "prefix") | .[0])) as $prefixes
      | [(.Versions // [])[], (.DeleteMarkers // [])[]
         | select($keys[.Key] or (.Key as $k | any($prefixes[]; . as $p | $k | startswith($p))))
         | {Key, VersionId}]
      | _nwise(1000) | {Objects: ., Quiet: true}' "$WORK/versions.json" | split -l 1 - "$WORK/delete-"
    compgen -G "$WORK/delete-*" >/dev/null || break
    for chunk in "$WORK"/delete-*; do
      mv "$chunk" "$chunk.json"
      aws_node "$node" s3api delete-objects --bucket "$bucket" --delete "file://$(basename "$chunk").json" >/dev/null
    done
  done
  # Unfinished multipart uploads and resumable sessions of seeded keys.
  aws_node "$node" s3api list-multipart-uploads --bucket "$bucket" --output json >"$WORK/uploads.json" 2>/dev/null || true
  [[ -s "$WORK/uploads.json" ]] || echo '{}' >"$WORK/uploads.json"
  jq -r --rawfile seeded "$WORK/seeded-keys.tsv" '
    ($seeded | split("\n") | map(select(length > 0) | split("\t")[0])) as $keys
    | (.Uploads // [])[] | select(.Key as $k | $keys | index($k)) | [.Key, .UploadId] | @tsv' "$WORK/uploads.json" |
    while IFS=$'\t' read -r key upload; do
      aws_node "$node" s3api abort-multipart-upload --bucket "$bucket" --key "$key" --upload-id "$upload" >/dev/null 2>&1 || true
    done
  aws_node "$node" s3api list-object-versions --bucket "$bucket" --output json >"$WORK/versions.json" 2>/dev/null || true
  [[ -s "$WORK/versions.json" ]] || echo '{}' >"$WORK/versions.json"
  jq '((.Versions // []) + (.DeleteMarkers // [])) | length' "$WORK/versions.json"
  rm -f "$WORK"/delete-*.json "$WORK/versions.json" "$WORK/uploads.json" "$WORK/seeded-keys.tsv"
}

delete_seeded_bucket() { # delete_seeded_bucket NODE BUCKET
  local node=$1 bucket=$2 status left
  ledger_has bucket "$node" "$bucket" || return 0
  # The settings seed applied go first: the bucket policy may deny deletes
  # (even to the owner key), lifecycle rules would act on what stays.
  aws_node "$node" s3api delete-bucket-policy --bucket "$bucket" >/dev/null 2>&1 || true
  aws_node "$node" s3api delete-bucket-lifecycle --bucket "$bucket" >/dev/null 2>&1 || true
  aws_node "$node" s3api delete-bucket-cors --bucket "$bucket" >/dev/null 2>&1 || true
  API_BASE=$(node_admin "$node") api DELETE "/admin/v1/buckets/$bucket/quota"
  API_BASE=$(node_admin "$node") api DELETE "/admin/v1/buckets/$bucket/residency"
  left=$(unseed_objects "$node" "$bucket")
  if [[ "$left" != 0 ]]; then
    ledger_add bucket "$node" "$bucket" kept
    seed_log "kept bucket $bucket on $node: seeded objects and settings removed, $left object version(s) created by hand stay"
    return 0
  fi
  status=$(s3_node "$node" DELETE "/$bucket")
  if [[ "$status" == 204 || "$status" == 404 ]]; then
    ledger_del bucket "$node" "$bucket"
    awk -F'\t' -v n="$node" -v b="$bucket" '!($1 == n && $2 == b)' "$OBJECTS" >"$OBJECTS.tmp" && mv "$OBJECTS.tmp" "$OBJECTS"
    seed_log "deleted bucket $bucket on $node"
  else
    warn "DeleteBucket $bucket on $node -> $status $(<"$TMP/s3"); run unseed again later"
  fi
}

BACKEND_NAME=""
backend_deleted() {
  api DELETE "/admin/v1/backends/$BACKEND_NAME"
  [[ "$API_STATUS" == 204 || "$API_STATUS" == 404 ]]
}

unseed_component() {
  seed_init "$1"
  [[ -s "$LEDGER" ]] || {
    log "nothing to remove: no seed ledger for $SEED_COMP ($LEDGER)"
    return 0
  }
  need_yes "$YES" "Remove the demo data seed created in the $SEED_COMP ($(wc -l <"$LEDGER") ledger entries)? Data created by hand stays."
  curl -fsS -o /dev/null "$ADMIN/health/ready" || die "$MAIN is not running ($ADMIN); start it with ./deploy.sh up $SEED_COMP"
  {
    local steps name value node prior failed=0
    steps=$(jq -c --arg c "$SEED_COMP" '[.[$c].steps[]]' "$SEED_JSON")
    # STS sessions (temporary credentials) issued during seeding.
    while IFS=$'\t' read -r _kind _node name _value; do
      api DELETE "/admin/v1/sts/sessions/$name"
      ledger_del sts "$MAIN" "$name"
      seed_log "revoked STS session $name -> $API_STATUS"
    done < <(awk -F'\t' '$1 == "sts"' "$LEDGER")
    # Bindings, users, access keys, roles: what seed.json declares and the ledger says seed created.
    while IFS= read -r name; do
      value=$(ledger_get binding "$MAIN" "$name") || continue
      [[ -n "$value" ]] && api DELETE "/admin/v1/bindings/$value"
      ledger_del binding "$MAIN" "$name"
      seed_log "deleted binding $name"
    done < <(jq -r '.[] | select(.type == "binding") | "\(.role)|\(.principalKind)|\(.principalId)"' <<<"$steps")
    # Bindings whose principal is a seeded key: the ledger holds the resolved id.
    while IFS=$'\t' read -r _kind _node name value; do
      [[ -n "$value" ]] && api DELETE "/admin/v1/bindings/$value"
      ledger_del binding "$MAIN" "$name"
      seed_log "deleted binding $name -> $API_STATUS"
    done < <(awk -F'\t' '$1 == "binding"' "$LEDGER")
    while IFS= read -r name; do
      ledger_has user "$MAIN" "$name" || continue
      api DELETE "/admin/v1/users/$name"
      [[ "$API_STATUS" == 2* || "$API_STATUS" == 404 ]] && ledger_del user "$MAIN" "$name"
      seed_log "deleted console user $name -> $API_STATUS"
    done < <(jq -r '.[] | select(.type == "user") | .username' <<<"$steps")
    while IFS= read -r name; do
      value=$(ledger_get key "$MAIN" "$name") || continue
      api DELETE "/admin/v1/access-keys/$value"
      [[ "$API_STATUS" == 2* || "$API_STATUS" == 404 ]] && ledger_del key "$MAIN" "$name"
      seed_log "deleted access key $name ($value) -> $API_STATUS"
    done < <(jq -r '.[] | select(.type == "access-key") | .name' <<<"$steps")
    while IFS= read -r name; do
      ledger_has role "$MAIN" "$name" || continue
      api DELETE "/admin/v1/roles/$name"
      [[ "$API_STATUS" == 2* || "$API_STATUS" == 404 ]] && ledger_del role "$MAIN" "$name"
      seed_log "deleted role $name -> $API_STATUS"
    done < <(jq -r '.[] | select(.type == "role") | .name' <<<"$steps")
    # Intent policies cannot be deleted (versioned history): restore the policy
    # that was in force before seed, if there was a custom one.
    while IFS= read -r name; do
      prior=$(ledger_get intent "$MAIN" "$name") || continue
      if [[ "$prior" != none ]]; then
        api_ok PUT "/admin/v1/intents/$name" "$(base64 -d <<<"$prior")"
        seed_log "intent policy $name: restored the policy in force before seed"
      else
        seed_log "intent policy $name: kept (the admin API keeps intent history and has no delete)"
      fi
      ledger_del intent "$MAIN" "$name"
    done < <(jq -r '.[] | select(.type == "intent") | .name' <<<"$steps")
    while IFS=$'\t' read -r _kind _node name prior; do
      prior=$(base64 -d <<<"$prior")
      if [[ "$prior" == null ]]; then
        api DELETE "/admin/v1/tenants/$name/quota"
      else
        api PUT "/admin/v1/tenants/$name/quota" "$prior"
      fi
      ledger_del tenant-quota "$MAIN" "$name"
      seed_log "tenant $name quota restored -> $API_STATUS"
    done < <(awk -F'\t' '$1 == "tenant-quota"' "$LEDGER")
    # Buckets on the main node, then backends, then buckets on other nodes
    # (the archive node keeps the backend's copies until the backend is gone).
    while IFS=$'\t' read -r node name; do
      [[ "$node" == main ]] && delete_seeded_bucket "$MAIN" "$name"
    done < <(jq -r '.[] | select(.type == "bucket") | [(.node // "main"), .name] | @tsv' <<<"$steps")
    while IFS= read -r name; do
      ledger_has backend "$MAIN" "$name" || continue
      BACKEND_NAME=$name
      seed_log "deleting backend $name (waits until garbage collection dropped its copies)"
      wait_for 240 "backend $name still holds copies" backend_deleted
      if [[ "$API_STATUS" == 204 || "$API_STATUS" == 404 ]]; then
        ledger_del backend "$MAIN" "$name"
        seed_log "deleted backend $name"
      else
        warn "backend $name: $API_STATUS $API_BODY; run unseed again later"
        failed=1
      fi
    done < <(jq -r '.[] | select(.type == "backend") | .name' <<<"$steps")
    while IFS=$'\t' read -r node name; do
      if [[ "$node" != main ]] && ! awk -F'\t' '$1 == "backend" { f = 1 } END { exit !f }' "$LEDGER"; then
        delete_seeded_bucket "$node" "$name"
      fi
    done < <(jq -r '.[] | select(.type == "bucket") | [(.node // "main"), .name] | @tsv' <<<"$steps")
    if awk -F'\t' '$4 != "kept" { f = 1 } END { exit !f }' "$LEDGER"; then
      warn "not everything was removed; left in $LEDGER:"
      sed 's/^/  /' "$LEDGER" >&2
      failed=1
    else
      # Kept buckets (with objects created by hand) stay in the ledger, so a
      # new seed may use them again. The generated content stays as a cache.
      [[ -s "$LEDGER" ]] || rm -f "$LEDGER"
      rm -rf "$DONE" "$KEYS_FILE" "$CREDS_FILE" "$OBJECTS" "$SEED_DIR/sts-session.txt" "$SEED_DIR/seeded"
      seed_log "demo data removed. The server keeps by design: the audit log, job history$([[ "$SEED_COMP" == stand ]] && echo ", migration history, the KEK rotation, intent policy versions")"
    fi
    exit "$failed"
  } 2>&1 | tee -a "$(log_file seed)"
  return "${PIPESTATUS[0]}"
}

# ==== server: the Docker Compose deployment over ssh ==============================
#
# The server runs deployments/compose/docker-compose.yml (image
# $DEPLOY_SERVER_IMAGE:<version>, data in the volume jafari-data) in
# ~/$DEPLOY_SERVER_DIR of the ssh user. The secrets file .env comes from
# $DEPLOY_SERVER_ENV_FILE on install and is never overwritten afterwards.

SERVER_HOST=""

server_usage() {
  cat <<EOF
Usage: ./deploy.sh server <action> [--host user@host] [--dry-run]

Actions:
  install            create ~/$DEPLOY_SERVER_DIR, copy the compose file and $DEPLOY_SERVER_ENV_FILE (as .env),
                     pull the image and start (refused when already installed: use update)
  update [version]   metadata backup first, then pull version (X.Y.Z, vX.Y.Z or a release tag;
                     default: this checkout's version $(checkout_version)) and recreate; the volume stays
  status             containers and /health/ready; exit 1 if not running
  logs               follow the container log
  down               stop and remove the containers; the data volume stays
  backup             'jafari-storage backup' (consistent metadata copy, safe while running) into
                     ~/$DEPLOY_SERVER_DIR/backups/ on the server, downloaded to $STATE_DIR/backups/<host>/

The host comes from --host or DEPLOY_HOST; no server command runs without one.
Needs on the server: docker with the compose plugin, the ssh user in the docker group.
EOF
}

checkout_version() { sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1; }

# run_remote CMD: one shell command on the server (printed with --dry-run).
run_remote() {
  local ssh_opts=()
  read -r -a ssh_opts <<<"$DEPLOY_SSH_OPTS"
  if [[ "$DEPLOY_DRY_RUN" == 1 ]]; then
    printf '+ ssh %s %s %q\n' "${ssh_opts[*]}" "$SERVER_HOST" "$1"
    return 0
  fi
  ssh "${ssh_opts[@]}" -o BatchMode=yes "$SERVER_HOST" "$1"
}

# copy_to LOCAL REMOTE_PATH MODE: a file into the server directory.
copy_to() {
  local ssh_opts=()
  read -r -a ssh_opts <<<"$DEPLOY_SSH_OPTS"
  if [[ "$DEPLOY_DRY_RUN" == 1 ]]; then
    printf '+ ssh %s %s %q < %s\n' "${ssh_opts[*]}" "$SERVER_HOST" "umask 077; cat > $2 && chmod $3 $2" "$1"
    return 0
  fi
  ssh "${ssh_opts[@]}" -o BatchMode=yes "$SERVER_HOST" "umask 077; cat > $2 && chmod $3 $2" <"$1"
}

copy_from() { # copy_from REMOTE_PATH LOCAL
  local ssh_opts=()
  read -r -a ssh_opts <<<"$DEPLOY_SSH_OPTS"
  if [[ "$DEPLOY_DRY_RUN" == 1 ]]; then
    printf '+ ssh %s %s %q > %s\n' "${ssh_opts[*]}" "$SERVER_HOST" "cat $1" "$2"
    return 0
  fi
  ssh "${ssh_opts[@]}" -o BatchMode=yes "$SERVER_HOST" "cat $1" >"$2"
}

# The image version from an argument: X.Y.Z, vX.Y.Z, a release tag, latest.
image_version() {
  local v=${1:-${DEPLOY_SERVER_VERSION:-$(checkout_version)}}
  if [[ "$v" =~ ^v?[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$ ]]; then
    echo "${v#v}"
  elif [[ "$v" == latest ]]; then
    echo latest
  elif git -C "$ROOT" rev-parse --verify --quiet "refs/tags/$v" >/dev/null; then
    usage_error "tag $v is not a release tag vX.Y.Z; images are published for releases only"
  else
    usage_error "'$v' is not a version: images are published as X.Y.Z (release tags vX.Y.Z) and latest, not for branches"
  fi
}

# The compose file for the server: the pinned image, no build section (the
# server has no source tree).
server_compose() { # server_compose VERSION OUT
  sed -e "s#^\(    image:\).*#\1 $DEPLOY_SERVER_IMAGE:$1#" \
    -e '/^    build:$/,/^      dockerfile:/d' "$ROOT/deployments/compose/docker-compose.yml" >"$2"
  grep -q "image: $DEPLOY_SERVER_IMAGE:$1" "$2" || die "could not pin the image in the compose file"
  [[ "$DEPLOY_DRY_RUN" == 1 ]] && log "compose file for the server: image $DEPLOY_SERVER_IMAGE:$1, no build section"
  return 0
}

DC="docker compose -f docker-compose.yml --env-file .env"

server_wait_healthy() {
  run_remote "cd $DEPLOY_SERVER_DIR && for i in \$(seq 1 60); do
    if command -v curl >/dev/null; then curl -fsS -o /dev/null http://127.0.0.1:9001/health/ready && exit 0;
    else $DC ps --status running --services | grep -qx storage && exit 0; fi; sleep 2; done;
    $DC ps; $DC logs --tail 40; exit 1" || die "the server did not become ready; see ./deploy.sh server logs"
}

server_backup() {
  local ts name local_dir
  ts=$(date -u +%Y%m%dT%H%M%SZ)
  name="metadata-$ts.db"
  run_remote "set -e; cd $DEPLOY_SERVER_DIR && mkdir -p backups && chmod 700 backups
    $DC exec -T storage jafari-storage backup /var/lib/jafari/data/.$name
    $DC cp storage:/var/lib/jafari/data/.$name backups/$name
    $DC exec -T storage rm -f /var/lib/jafari/data/.$name
    if $DC exec -T storage test -f /var/lib/jafari/data/keys/master.key; then
      $DC cp storage:/var/lib/jafari/data/keys/master.key backups/master-$ts.key && chmod 600 backups/master-$ts.key; fi
    chmod 600 backups/$name; ls -l backups/$name" || die "backup failed"
  local_dir="$STATE_DIR/backups/${SERVER_HOST//[^A-Za-z0-9._-]/_}"
  if [[ "$DEPLOY_DRY_RUN" != 1 ]]; then
    mkdir -p "$local_dir"
    chmod 700 "$STATE_DIR/backups" "$local_dir"
  fi
  copy_from "$DEPLOY_SERVER_DIR/backups/$name" "$local_dir/$name"
  log "metadata backup: server ~/$DEPLOY_SERVER_DIR/backups/$name, local $local_dir/$name"
  log "the master key (when not set through JAFARI_SECURITY__MASTER_KEY) is copied next to it on the server only; object data stays in the volume jafari-data"
}

cmd_server() {
  local action=${ARGS[0]:-}
  if [[ -z "$action" || "$action" == --help || "$action" == help ]]; then
    server_usage
    [[ -n "$action" ]] && return 0
    exit 2
  fi
  case "$action" in
    install | status | logs | down | backup) max_args 1 "server $action" ;;
    update) max_args 2 "server update" ;;
    *) usage_error "unknown server action '$action' (install, update, status, logs, down, backup)" ;;
  esac
  SERVER_HOST=${SERVER_HOST_ARG:-$DEPLOY_HOST}
  [[ -n "$SERVER_HOST" ]] || usage_error "no server: pass --host user@host or set DEPLOY_HOST (deploy.env)"
  [[ "$SERVER_HOST" =~ ^[A-Za-z0-9._@:-]+$ ]] || usage_error "invalid host '$SERVER_HOST'"
  [[ "$DEPLOY_SERVER_DIR" =~ ^[A-Za-z0-9._/~-]+$ ]] || usage_error "invalid DEPLOY_SERVER_DIR '$DEPLOY_SERVER_DIR'"
  local done_word=""
  if [[ "$DEPLOY_DRY_RUN" == 1 ]]; then
    log "dry run: printing the commands for $SERVER_HOST, nothing runs"
    done_word="(dry run) "
  fi
  local version compose env_file
  case "$action" in
    install)
      version=$(image_version "${ARGS[1]:-}")
      env_file=$DEPLOY_SERVER_ENV_FILE
      [[ "$env_file" == /* ]] || env_file="$ROOT/$env_file"
      [[ -f "$env_file" ]] || usage_error "no secrets file $env_file: cp .env.example .env, set real values (or set DEPLOY_SERVER_ENV_FILE)"
      grep -q 'change-me' "$env_file" && usage_error "$env_file still has change-me placeholders; set real secrets first"
      run_remote "docker compose version >/dev/null" || die "docker compose is not available on $SERVER_HOST"
      if [[ "$DEPLOY_DRY_RUN" != 1 ]] && run_remote "test -f $DEPLOY_SERVER_DIR/docker-compose.yml"; then
        usage_error "already installed on $SERVER_HOST (~/$DEPLOY_SERVER_DIR); use ./deploy.sh server update"
      fi
      compose=$(mktemp)
      server_compose "$version" "$compose"
      run_remote "mkdir -p $DEPLOY_SERVER_DIR && chmod 700 $DEPLOY_SERVER_DIR"
      copy_to "$compose" "$DEPLOY_SERVER_DIR/docker-compose.yml" 644
      copy_to "$env_file" "$DEPLOY_SERVER_DIR/.env" 600
      rm -f "$compose"
      run_remote "cd $DEPLOY_SERVER_DIR && $DC pull && $DC up -d --no-build"
      server_wait_healthy
      log "${done_word}installed $DEPLOY_SERVER_IMAGE:$version on $SERVER_HOST (S3 :9000, console on the server's 127.0.0.1:9001)"
      ;;
    update)
      version=$(image_version "${ARGS[1]:-}")
      if [[ "$DEPLOY_DRY_RUN" != 1 ]]; then
        run_remote "test -f $DEPLOY_SERVER_DIR/docker-compose.yml" || usage_error "not installed on $SERVER_HOST; use ./deploy.sh server install"
      fi
      log "backup before the update"
      server_backup
      compose=$(mktemp)
      server_compose "$version" "$compose"
      copy_to "$compose" "$DEPLOY_SERVER_DIR/docker-compose.yml.new" 644
      rm -f "$compose"
      run_remote "cd $DEPLOY_SERVER_DIR && cp docker-compose.yml docker-compose.yml.previous && mv docker-compose.yml.new docker-compose.yml && $DC pull && $DC up -d --no-build"
      server_wait_healthy
      log "${done_word}updated $SERVER_HOST to $DEPLOY_SERVER_IMAGE:$version (previous compose file: docker-compose.yml.previous)"
      ;;
    status)
      run_remote "cd $DEPLOY_SERVER_DIR 2>/dev/null || { echo 'not installed'; exit 1; }
        $DC ps
        if command -v curl >/dev/null; then curl -fsS http://127.0.0.1:9001/health/ready >/dev/null && echo 'storage  ready  http://127.0.0.1:9001/health/ready' || { echo 'storage  NOT READY'; exit 1; }
        else $DC ps --status running --services | grep -qx storage || exit 1; fi"
      ;;
    logs) run_remote "cd $DEPLOY_SERVER_DIR && $DC logs --tail 200 $([[ "$FOLLOW" == 1 ]] && echo -f)" ;;
    down) run_remote "cd $DEPLOY_SERVER_DIR && $DC down" ;;
    backup) server_backup ;;
  esac
}

# ==== commands ===================================================================

YES=0
FOLLOW=1
SEED_FORCE=0
SERVER_HOST_ARG=""
ARGS=()

parse_flags() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --yes | -y) YES=1 ;;
      --no-follow) FOLLOW=0 ;;
      --force) SEED_FORCE=1 ;;
      --dry-run) DEPLOY_DRY_RUN=1 ;;
      --host)
        [[ $# -ge 2 ]] || usage_error "--host needs a value"
        SERVER_HOST_ARG=$2
        shift
        ;;
      --host=*) SERVER_HOST_ARG=${1#--host=} ;;
      -h | --help) ARGS+=(--help) ;;
      -) ARGS+=(-) ;;
      -*) usage_error "unknown option $1 (./deploy.sh help)" ;;
      *) ARGS+=("$1") ;;
    esac
    shift
  done
}

max_args() { # max_args N COMMAND
  ((${#ARGS[@]} <= $1)) || usage_error "too many arguments for $2 (./deploy.sh help)"
}

cmd_up() {
  local comp
  comp=$(component_arg stand "${ARGS[0]:-}")
  case "$comp" in
    stand)
      up_stand
      if [[ "$DEPLOY_SEED" == 1 && ! -f "$STATE_DIR/seed/stand/seeded" ]]; then
        log "first start of the stand: seeding the demo data (DEPLOY_SEED=0 skips it; later: ./deploy.sh seed)"
        seed_component stand
      fi
      ;;
    cluster) up_cluster ;;
    all)
      up_stand
      up_cluster
      ;;
  esac
  echo
  cmd_status || true
}

cmd_down() {
  local comp
  comp=$(component_arg all "${ARGS[0]:-}")
  case "$comp" in
    stand) down_stand ;;
    cluster) down_cluster ;;
    all)
      down_cluster
      down_stand
      ;;
  esac
}

cmd_restart() {
  local comp
  comp=$(component_arg stand "${ARGS[0]:-}")
  ARGS=("$comp")
  cmd_down
  DEPLOY_SEED=0 cmd_up
}

cmd_logs() {
  local name=${ARGS[0]:-stand} files=() f
  case "$name" in
    stand) files=(primary archive oidc) ;;
    cluster) files=(c1 c2 c3) ;;
    primary | archive | oidc | c1 | c2 | c3) files=("$name") ;;
    seed) files=(seed) ;;
    *) usage_error "unknown log '$name' (stand, cluster, primary, archive, oidc, c1, c2, c3, seed)" ;;
  esac
  local paths=()
  for f in "${files[@]}"; do
    [[ -f "$(log_file "$f")" ]] && paths+=("$(log_file "$f")")
  done
  ((${#paths[@]})) || die "no log yet for $name in $STATE_DIR/logs/"
  if [[ "$FOLLOW" == 1 ]]; then
    exec tail -n 100 -F "${paths[@]}"
  fi
  tail -n 100 "${paths[@]}"
}

cmd_reset() {
  local comp
  comp=$(component_arg all "${ARGS[0]:-}")
  case "$comp" in
    stand)
      need_yes "$YES" "Stop the stand and delete its data ($STATE_DIR/data/{primary,archive}, seed records)?"
      down_stand
      rm -rf "$STATE_DIR/data/primary" "$STATE_DIR/data/archive" "$STATE_DIR/seed/stand"
      ;;
    cluster)
      need_yes "$YES" "Stop the cluster and delete its data ($STATE_DIR/data/c1..c3, volume $PG_VOLUME, seed records)?"
      down_cluster
      rm -rf "$STATE_DIR/data/c1" "$STATE_DIR/data/c2" "$STATE_DIR/data/c3" "$STATE_DIR/seed/cluster"
      remove_pg_volume
      ;;
    all)
      need_yes "$YES" "Stop everything and delete all local data in $STATE_DIR (and volume $PG_VOLUME)?"
      down_cluster
      down_stand
      remove_pg_volume
      # Keeps the switch history (state) and server backups.
      rm -rf "$STATE_DIR/data" "$STATE_DIR/logs" "$STATE_DIR/pids" "$STATE_DIR/seed"
      ;;
  esac
  log "reset done"
}

remove_pg_volume() {
  docker_ok || return 0
  if [[ "$(docker volume inspect -f '{{index .Labels "jafari.deploy.project"}}/{{index .Labels "jafari.deploy.name"}}' "$PG_VOLUME" 2>/dev/null)" == "$PROJECT/$DEPLOY_NAME" ]]; then
    log "removing volume $PG_VOLUME"
    docker volume rm "$PG_VOLUME" >/dev/null
  fi
}

cmd_test() {
  use_cargo
  log "cargo fmt --check"
  (cd "$ROOT" && cargo fmt --all --check)
  log "cargo clippy"
  (cd "$ROOT" && CARGO_TARGET_DIR="$TARGET_DIR" cargo clippy --workspace --all-targets --locked -- -D warnings)
  log "cargo test (Vault, PostgreSQL and KMS tests run only with their JAFARI_TEST_* variables; see DEVELOPMENT.md)"
  (cd "$ROOT" && CARGO_TARGET_DIR="$TARGET_DIR" cargo test --workspace --locked)
  use_node
  log "console: lint, tests, build"
  (cd "$ROOT/console" && npm ci --no-audit --no-fund --loglevel=error && npm run lint && npm test && npm run build)
  if have helm && have kubeconform; then
    log "Helm chart and Kubernetes manifests"
    "$ROOT/scripts/helm-check.sh"
  else
    warn "helm or kubeconform not installed: skipping scripts/helm-check.sh (CI runs it)"
  fi
  log "all checks passed"
}

# state file: current=<ref> and previous=<ref>
state_get() { [[ -f "$STATE_DIR/state" ]] && sed -n "s/^$1=//p" "$STATE_DIR/state" | head -n 1 || true; }

current_ref() {
  local branch
  branch=$(git -C "$ROOT" symbolic-ref --quiet --short HEAD 2>/dev/null || true)
  if [[ -n "$branch" ]]; then echo "$branch"; else git -C "$ROOT" rev-parse --short HEAD; fi
}

cmd_switch() {
  max_args 1 switch
  local target=${ARGS[0]:-}
  [[ -n "$target" ]] || usage_error "usage: ./deploy.sh switch <branch|tag|commit> | -"
  if [[ "$target" == - ]]; then
    target=$(state_get previous)
    [[ -n "$target" ]] || usage_error "no previous ref recorded in $STATE_DIR/state"
  fi
  git -C "$ROOT" rev-parse --verify --quiet "$target^{commit}" >/dev/null ||
    git -C "$ROOT" rev-parse --verify --quiet "origin/$target^{commit}" >/dev/null ||
    usage_error "unknown ref '$target'"
  if [[ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no)" ]]; then
    usage_error "the working tree has local changes; commit or stash them first"
  fi
  local from was_stand=0 was_cluster=0
  from=$(current_ref)
  running primary && was_stand=1
  cluster_started && running c1 && was_cluster=1
  ARGS=(all)
  cmd_down
  log "git switch $target (from $from)"
  if git -C "$ROOT" show-ref --verify --quiet "refs/heads/$target"; then
    git -C "$ROOT" switch --quiet "$target"
  elif git -C "$ROOT" show-ref --verify --quiet "refs/remotes/origin/$target"; then
    git -C "$ROOT" switch --quiet --track "origin/$target"
  else
    git -C "$ROOT" switch --quiet --detach "$target"
  fi
  mkdir -p "$STATE_DIR"
  printf 'current=%s\nprevious=%s\n' "$target" "$from" >"$STATE_DIR/state"
  # The new checkout's deploy.sh builds and starts.
  local again=("$ROOT/deploy.sh")
  if [[ "$DEPLOY_SKIP_BUILD" != 1 ]]; then
    "${again[@]}" build
  fi
  ((was_stand)) && DEPLOY_SKIP_BUILD=1 DEPLOY_SEED=0 "${again[@]}" up stand
  ((was_cluster)) && DEPLOY_SKIP_BUILD=1 "${again[@]}" up cluster
  ((was_stand || was_cluster)) || log "nothing was running; start with ./deploy.sh up"
  log "switched to $target (./deploy.sh switch - goes back to $from)"
}

cmd_cli() {
  ((${#ARGS[@]} >= 2)) || usage_error "usage: ./deploy.sh cli <primary|archive|c1|c2|c3> <command> [args...]"
  node_cli "${ARGS[@]}"
}

main() {
  local cmd=${1:-help}
  [[ $# -gt 0 ]] && shift
  parse_flags "$@"
  case "$cmd" in
    help | -h | --help) usage ;;
    doctor) cmd_doctor ;;
    up) max_args 1 up && cmd_up ;;
    down) max_args 1 down && cmd_down ;;
    restart) max_args 1 restart && cmd_restart ;;
    status) cmd_status ;;
    logs) max_args 1 logs && cmd_logs ;;
    reset) max_args 1 reset && cmd_reset ;;
    build) cmd_build ;;
    test) cmd_test ;;
    switch) cmd_switch ;;
    config) cmd_config ;;
    seed) max_args 1 seed && seed_component "$(seed_component_arg "${ARGS[0]:-}")" ;;
    unseed) max_args 1 unseed && unseed_component "$(seed_component_arg "${ARGS[0]:-}")" ;;
    server) cmd_server ;;
    cli) cmd_cli ;;
    *) usage_error "unknown command '$cmd' (./deploy.sh help)" ;;
  esac
}

main "$@"
