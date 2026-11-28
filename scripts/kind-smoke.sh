#!/usr/bin/env bash
# Install the Helm chart into a throwaway kind cluster and exercise it:
#
#   1. build the image from deployments/docker/Dockerfile (SKIP_BUILD=1 uses
#      an existing $IMAGE) and create a kind cluster (control plane + two
#      workers; PostgreSQL runs on the control plane);
#   2. standalone release in a namespace enforcing the restricted Pod
#      Security Standard: helm test, S3 smoke through a port-forward (AWS CLI:
#      bucket, multipart upload/download, list, presigned GET), /health/ready
#      and /metrics, an upgrade with a changed value (generated secrets and
#      the master key must not change), uninstall + reinstall reusing the
#      kept Secret and the PVC;
#   3. cluster release (3 pods, PostgreSQL in the cluster, NetworkPolicy
#      with restricted egress): every node registers, a write through one
#      pod is readable through the others, a deleted pod rejoins, and with
#      one kind node paused reads and writes keep working through the
#      others and the node rejoins afterwards.
#
#   scripts/kind-smoke.sh
#   SKIP_BUILD=1 IMAGE=jafari-storage:dev KEEP=1 scripts/kind-smoke.sh
#
# Needs docker, kind, kubectl, helm (3.x or 4.x), curl (>= 7.75, for
# --aws-sigv4) and openssl. Pulls postgres:17, curlimages/curl and
# amazon/aws-cli when missing. Deletes the kind cluster at the end unless
# KEEP=1. kind's default CNI (kindnet) enforces NetworkPolicy.
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER=${KIND_CLUSTER:-jafari-smoke}
IMAGE=${IMAGE:-jafari-storage:kind-smoke}
NODE_IMAGE=${KIND_NODE_IMAGE:-} # empty: kind's default node image
POSTGRES_IMAGE=postgres:17
TEST_IMAGE=curlimages/curl:8.23.0
AWS_IMAGE=amazon/aws-cli:2.27.49
CHART=deployments/helm/jafari-storage
PORT=${PORT_BASE:-39000}

WORK=$(mktemp -d)
PIDS=()
PAUSED=""
cleanup() {
  local status=$?
  for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  [[ -n $PAUSED ]] && docker unpause "$PAUSED" >/dev/null 2>&1 || true
  if [[ $status -ne 0 ]]; then
    echo "FAILED (exit $status)" >&2
    kubectl get pods -A -o wide >&2 || true
  fi
  if [[ ${KEEP:-0} == 1 ]]; then
    echo "kept kind cluster $CLUSTER (kind delete cluster --name $CLUSTER)"
  else
    kind delete cluster --name "$CLUSTER" >/dev/null 2>&1 || true
  fi
  rm -rf "$WORK"
  exit "$status"
}
trap cleanup EXIT

step() { printf '\n== %s\n' "$*"; }
fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# --- images and cluster ------------------------------------------------------

if [[ ${SKIP_BUILD:-0} != 1 ]]; then
  step "build $IMAGE"
  docker build -f deployments/docker/Dockerfile -t "$IMAGE" .
fi
for image in "$POSTGRES_IMAGE" "$TEST_IMAGE" "$AWS_IMAGE"; do
  docker image inspect "$image" >/dev/null 2>&1 || docker pull -q "$image"
done

step "kind cluster $CLUSTER"
cat >"$WORK/kind.yaml" <<'EOF'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
  - role: worker
  - role: worker
EOF
kind create cluster --name "$CLUSTER" --config "$WORK/kind.yaml" --wait 300s \
  ${NODE_IMAGE:+--image "$NODE_IMAGE"}
kubectl config use-context "kind-$CLUSTER" >/dev/null

load_image() {
  # `kind load docker-image` fails for images pulled into Docker's
  # containerd image store (multi-platform index, one platform present);
  # a single-platform archive works everywhere.
  kind load docker-image --name "$CLUSTER" "$1" >/dev/null 2>&1 && return
  docker save --platform "linux/$(docker version -f '{{.Server.Arch}}')" -o "$WORK/image.tar" "$1"
  kind load image-archive --name "$CLUSTER" "$WORK/image.tar" >/dev/null
  rm -f "$WORK/image.tar"
}
for image in "$IMAGE" "$POSTGRES_IMAGE" "$TEST_IMAGE"; do
  echo "loading $image"
  load_image "$image"
done

# --- helpers -----------------------------------------------------------------

secret() { kubectl -n "$1" get secret "$2" -o jsonpath="{.data.$3}" | base64 -d; }

# port_forward <ns> <resource> <local:remote>...: waits until the first port answers.
port_forward() {
  local ns=$1 target=$2 first=${3%%:*}
  kubectl -n "$ns" port-forward "$target" "${@:3}" >"$WORK/pf-$first.log" 2>&1 &
  PIDS+=($!)
  for _ in $(seq 30); do
    curl -s -o /dev/null "http://127.0.0.1:$first/" && return
    sleep 1
  done
  cat "$WORK/pf-$first.log" >&2
  fail "port-forward to $target"
}

# s3 <access key> <secret key> curl-args...
s3() {
  local ak=$1 sk=$2
  shift 2
  curl -sS --max-time 60 --aws-sigv4 "aws:amz:us-east-1:s3" --user "$ak:$sk" "$@"
}

# live_nodes <admin port> <token>: number of live nodes in /admin/v1/cluster.
live_nodes() {
  curl -fsS -H "Authorization: Bearer $2" "http://127.0.0.1:$1/admin/v1/cluster" |
    grep -o '"live":true' | wc -l
}

wait_live() { # <admin port> <token> <count>
  for _ in $(seq 90); do
    [[ $(live_nodes "$1" "$2" 2>/dev/null || echo 0) -eq $3 ]] && return
    sleep 2
  done
  fail "expected $3 live nodes"
}

values_common() {
  cat <<EOF
image:
  repository: ${IMAGE%:*}
  tag: ${IMAGE##*:}
  pullPolicy: Never
persistence:
  size: 2Gi
resources:
  requests:
    cpu: 100m
    memory: 128Mi
config:
  storage:
    min_free_bytes: 104857600
EOF
}

restricted_namespace() {
  kubectl create namespace "$1" >/dev/null
  kubectl label namespace "$1" pod-security.kubernetes.io/enforce=restricted \
    pod-security.kubernetes.io/enforce-version=latest >/dev/null
}

# --- standalone --------------------------------------------------------------

NS=smoke-standalone
REL=storage
FULL=$REL-jafari-storage
step "standalone: helm install"
restricted_namespace "$NS"
values_common >"$WORK/standalone.yaml"
helm install "$REL" "$CHART" -n "$NS" -f "$WORK/standalone.yaml" --wait --timeout 5m >/dev/null
helm test "$REL" -n "$NS" >/dev/null && echo "helm test passed"

step "standalone: security context"
kubectl -n "$NS" exec "$FULL-0" -- id
kubectl -n "$NS" exec "$FULL-0" -- sh -c 'touch /usr/probe 2>/dev/null && exit 1; touch /tmp/probe /var/lib/jafari/data/probe && rm /tmp/probe /var/lib/jafari/data/probe' ||
  fail "root file system must be read-only, /tmp and the data volume writable"
[[ $(kubectl -n "$NS" exec "$FULL-0" -- id -u) == 10001 ]] || fail "uid"
echo "read-only root, writable /tmp and data volume, uid 10001"

step "standalone: S3 through a port-forward"
port_forward "$NS" "svc/$FULL" "$PORT:9000"
port_forward "$NS" "svc/$FULL-admin" "$((PORT + 1)):9001"
AK=$(secret "$NS" "$FULL" root-access-key)
SK=$(secret "$NS" "$FULL" root-secret-key)
head -c 20971520 /dev/urandom >"$WORK/big.bin"
aws() {
  docker run --rm --network host -v "$WORK:/w" -w /w \
    -e AWS_ACCESS_KEY_ID="$AK" -e AWS_SECRET_ACCESS_KEY="$SK" -e AWS_DEFAULT_REGION=us-east-1 \
    "$AWS_IMAGE" --endpoint-url "http://127.0.0.1:$PORT" "$@"
}
aws s3 mb s3://smoke
aws s3 cp --only-show-errors big.bin s3://smoke/big.bin # multipart (> 8 MiB)
aws s3 cp --only-show-errors s3://smoke/big.bin got.bin
cmp "$WORK/big.bin" "$WORK/got.bin" || fail "multipart round trip"
aws s3api head-object --bucket smoke --key big.bin --query ETag --output text | grep -q -- '-3' ||
  fail "expected a 3-part multipart ETag"
aws s3 ls s3://smoke/ | grep -q big.bin || fail "list"
url=$(aws s3 presign s3://smoke/big.bin --expires-in 300 | tr -d '\r')
curl -fsS "$url" | cmp - "$WORK/big.bin" || fail "presigned GET"
echo "bucket, multipart upload/download, list, presigned GET"
curl -fsS "http://127.0.0.1:$((PORT + 1))/health/ready" | grep -q '"status":"ready"' || fail "/health/ready"
curl -fsS "http://127.0.0.1:$((PORT + 1))/metrics" | grep -q '^jafari_' || fail "/metrics"
echo "/health/ready and /metrics"

step "standalone: upgrade with a changed value"
before=$(kubectl -n "$NS" get secret "$FULL" -o jsonpath='{.data}')
key_before=$(kubectl -n "$NS" exec "$FULL-0" -- sha256sum /var/lib/jafari/data/keys/master.key)
uid=$(kubectl -n "$NS" get pod "$FULL-0" -o jsonpath='{.metadata.uid}')
helm upgrade "$REL" "$CHART" -n "$NS" --reuse-values --wait >/dev/null
[[ $uid == $(kubectl -n "$NS" get pod "$FULL-0" -o jsonpath='{.metadata.uid}') ]] ||
  fail "an upgrade without changes restarted the pod"
helm upgrade "$REL" "$CHART" -n "$NS" --reuse-values --set config.logging.level=debug --wait >/dev/null
kubectl -n "$NS" rollout status "statefulset/$FULL" --timeout=180s >/dev/null
[[ $before == $(kubectl -n "$NS" get secret "$FULL" -o jsonpath='{.data}') ]] || fail "generated secrets changed"
[[ $key_before == $(kubectl -n "$NS" exec "$FULL-0" -- sha256sum /var/lib/jafari/data/keys/master.key) ]] ||
  fail "master key changed"
echo "no-op upgrade kept the pod; config change rolled it; secrets and master key unchanged"

step "standalone: uninstall and reinstall"
helm uninstall "$REL" -n "$NS" --wait >/dev/null
kubectl -n "$NS" get secret "$FULL" >/dev/null || fail "Secret not kept"
kubectl -n "$NS" wait --for=delete "pod/$FULL-0" --timeout=120s >/dev/null 2>&1 || true
helm install "$REL" "$CHART" -n "$NS" -f "$WORK/standalone.yaml" --wait --timeout 5m >/dev/null
[[ $before == $(kubectl -n "$NS" get secret "$FULL" -o jsonpath='{.data}') ]] || fail "kept Secret not adopted"
port_forward "$NS" "pod/$FULL-0" "$((PORT + 2)):9000"
s3 "$AK" "$SK" -f "http://127.0.0.1:$((PORT + 2))/smoke/big.bin" | cmp - "$WORK/big.bin" || fail "data after reinstall"
echo "Secret and PVC reused, object still readable"
helm uninstall "$REL" -n "$NS" --wait >/dev/null
kubectl delete namespace "$NS" --wait=false >/dev/null

# --- cluster -----------------------------------------------------------------

step "PostgreSQL"
kubectl apply -f - >/dev/null <<EOF
apiVersion: v1
kind: Namespace
metadata:
  name: db
---
apiVersion: v1
kind: Service
metadata:
  name: postgres
  namespace: db
spec:
  selector: {app: postgres}
  ports: [{name: pg, port: 5432}]
---
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: postgres
  namespace: db
spec:
  serviceName: postgres
  replicas: 1
  selector:
    matchLabels: {app: postgres}
  template:
    metadata:
      labels: {app: postgres}
    spec:
      # On the control plane: pausing a worker must not stop the metadata store.
      nodeSelector: {node-role.kubernetes.io/control-plane: ""}
      tolerations:
        - {key: node-role.kubernetes.io/control-plane, operator: Exists, effect: NoSchedule}
      containers:
        - name: postgres
          image: $POSTGRES_IMAGE
          imagePullPolicy: Never
          env:
            - {name: POSTGRES_USER, value: jafari}
            - {name: POSTGRES_PASSWORD, value: kind-smoke}
            - {name: POSTGRES_DB, value: jafari}
            - {name: PGDATA, value: /var/lib/postgresql/data/pgdata}
          readinessProbe:
            exec: {command: [pg_isready, -U, jafari, -d, jafari]}
            periodSeconds: 3
          volumeMounts:
            - {name: data, mountPath: /var/lib/postgresql/data}
  volumeClaimTemplates:
    - metadata: {name: data}
      spec:
        accessModes: [ReadWriteOnce]
        resources: {requests: {storage: 1Gi}}
EOF
kubectl -n db rollout status statefulset/postgres --timeout=180s >/dev/null

NS=smoke-cluster
step "cluster: helm install (3 pods)"
restricted_namespace "$NS"
{
  values_common
  cat <<EOF
  metadata:
    backend: postgres
    postgres_max_connections: 8
  cluster:
    replicas: 2
    write_quorum: 2
replicaCount: 3
cluster:
  enabled: true
postgresql:
  url: postgres://jafari:kind-smoke@postgres.db.svc:5432/jafari
topologySpreadConstraints:
  - maxSkew: 1
    topologyKey: kubernetes.io/hostname
    whenUnsatisfiable: DoNotSchedule
    nodeTaintsPolicy: Honor # leave the control plane out
    labelSelector:
      matchLabels:
        app.kubernetes.io/name: jafari-storage
        app.kubernetes.io/instance: "{{ .Release.Name }}"
networkPolicy:
  enabled: true
  egress:
    allowAll: false
    extra:
      - to:
          - namespaceSelector:
              matchLabels:
                kubernetes.io/metadata.name: db
        ports:
          - port: 5432
            protocol: TCP
EOF
} >"$WORK/cluster.yaml"
helm install "$REL" "$CHART" -n "$NS" -f "$WORK/cluster.yaml" --wait --timeout 6m >/dev/null
helm test "$REL" -n "$NS" >/dev/null && echo "helm test passed"
AK=$(secret "$NS" "$FULL" root-access-key)
SK=$(secret "$NS" "$FULL" root-secret-key)
TOKEN=$(secret "$NS" "$FULL" admin-token)

# (Re)open port-forwards to every pod (they break when a pod goes away).
forward_pods() {
  for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  PIDS=()
  for i in 0 1 2; do
    port_forward "$NS" "pod/$FULL-$i" "$((PORT + 10 + i)):9000" "$((PORT + 20 + i)):9001"
  done
}
# started_at <admin port> <pod>: when that node last registered.
started_at() {
  curl -fsS -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:$1/admin/v1/cluster" |
    grep -o "\"id\":\"$2\"[^}]*" | grep -o '"startedAt":"[^"]*"'
}
forward_pods
wait_live "$((PORT + 20))" "$TOKEN" 3
echo "3 nodes registered and live"

# The pod alone on its kind node is the one to lose (the spread constraint
# puts 2 + 1 pods on the two workers).
VICTIM=""
for i in 0 1 2; do
  node=$(kubectl -n "$NS" get pod "$FULL-$i" -o jsonpath='{.spec.nodeName}')
  count=$(kubectl -n "$NS" get pods -l app.kubernetes.io/component=storage -o jsonpath='{range .items[*]}{.spec.nodeName}{"\n"}{end}' | grep -cx "$node")
  if [[ $count -eq 1 ]]; then VICTIM=$i VICTIM_NODE=$node; fi
done
[[ -n $VICTIM ]] || fail "no pod runs alone on a node"
OTHERS=()
for i in 0 1 2; do [[ $i == "$VICTIM" ]] || OTHERS+=("$i"); done
s3port() { echo $((PORT + 10 + $1)); }

step "cluster: write through $FULL-$VICTIM, read through the others"
head -c 3000000 /dev/urandom >"$WORK/obj.bin"
s3 "$AK" "$SK" -f -X PUT "http://127.0.0.1:$(s3port "$VICTIM")/cluster-smoke" -o /dev/null
s3 "$AK" "$SK" -f -X PUT --data-binary "@$WORK/obj.bin" "http://127.0.0.1:$(s3port "$VICTIM")/cluster-smoke/obj.bin" -o /dev/null
for i in "${OTHERS[@]}"; do
  s3 "$AK" "$SK" -f "http://127.0.0.1:$(s3port "$i")/cluster-smoke/obj.bin" | cmp - "$WORK/obj.bin" ||
    fail "read through $FULL-$i"
done
echo "readable through $FULL-${OTHERS[0]} and $FULL-${OTHERS[1]}"

step "cluster: delete $FULL-${OTHERS[0]} while reading through $FULL-${OTHERS[1]}"
started=$(started_at "$((PORT + 20 + VICTIM))" "$FULL-${OTHERS[0]}")
kubectl -n "$NS" delete pod "$FULL-${OTHERS[0]}" --wait=false >/dev/null
for _ in $(seq 10); do
  s3 "$AK" "$SK" -f "http://127.0.0.1:$(s3port "${OTHERS[1]}")/cluster-smoke/obj.bin" | cmp - "$WORK/obj.bin" ||
    fail "read while a pod restarts"
  sleep 1
done
kubectl -n "$NS" wait --for=condition=Ready "pod/$FULL-${OTHERS[0]}" --timeout=180s >/dev/null
wait_live "$((PORT + 20 + VICTIM))" "$TOKEN" 3
[[ $started != $(started_at "$((PORT + 20 + VICTIM))" "$FULL-${OTHERS[0]}") ]] ||
  fail "the restarted pod did not register again"
forward_pods
echo "reads kept working; the pod rejoined"

step "cluster: pause kind node $VICTIM_NODE ($FULL-$VICTIM)"
docker pause "$VICTIM_NODE" >/dev/null
PAUSED=$VICTIM_NODE
wait_live "$((PORT + 20 + OTHERS[1]))" "$TOKEN" 2
for i in "${OTHERS[@]}"; do
  s3 "$AK" "$SK" -f "http://127.0.0.1:$(s3port "$i")/cluster-smoke/obj.bin" | cmp - "$WORK/obj.bin" ||
    fail "read through $FULL-$i with $VICTIM_NODE paused"
done
s3 "$AK" "$SK" -f -X PUT --data-binary "@$WORK/obj.bin" \
  "http://127.0.0.1:$(s3port "${OTHERS[1]}")/cluster-smoke/during-outage.bin" -o /dev/null ||
  fail "write with one node down"
echo "reads and writes work through the remaining nodes"
docker unpause "$VICTIM_NODE" >/dev/null
PAUSED=""
kubectl wait --for=condition=Ready "node/$VICTIM_NODE" --timeout=180s >/dev/null
wait_live "$((PORT + 20 + OTHERS[1]))" "$TOKEN" 3
# The port-forward to the paused pod may have broken; open new ones.
forward_pods
s3 "$AK" "$SK" -f "http://127.0.0.1:$(s3port "$VICTIM")/cluster-smoke/during-outage.bin" | cmp - "$WORK/obj.bin" ||
  fail "object written during the outage, read through the node that was down"
echo "node rejoined and serves the object written while it was down"

step "kind smoke passed"
