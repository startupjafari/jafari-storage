#!/usr/bin/env bash
# Lint and render the Helm chart (defaults and every ci/*-values.yaml), check
# that invalid combinations fail with a clear message, build the plain
# manifests, and validate everything with kubeconform.
#
#   scripts/helm-check.sh
#
# Needs helm (3.x or 4.x) and kubeconform on PATH; kubectl or kustomize for
# deployments/kubernetes (skipped when neither is installed). kubeconform
# downloads the Kubernetes JSON schemas (and the ServiceMonitor schema from
# the datreeio CRDs catalog) on first use.
set -euo pipefail
cd "$(dirname "$0")/.."

CHART=deployments/helm/jafari-storage
KUBE_VERSION=${KUBE_VERSION:-1.33.0}
CRD_SCHEMAS='https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'
KUBECONFORM=(kubeconform -strict -summary -kubernetes-version "$KUBE_VERSION"
  -schema-location default -schema-location "$CRD_SCHEMAS")

OUT=$(mktemp -d)
trap 'rm -rf "$OUT"' EXIT

helm version --short
kubeconform -v

render() {
  local name=$1
  shift
  echo "== $name"
  helm lint --strict "$CHART" "$@"
  helm template ci "$CHART" --namespace storage "$@" >"$OUT/$name.yaml"
  "${KUBECONFORM[@]}" "$OUT/$name.yaml"
}

render default
for values in "$CHART"/ci/*-values.yaml; do
  render "$(basename "$values" -values.yaml)" -f "$values"
done

expect_failure() {
  local message=$1 output
  shift
  if output=$(helm template ci "$CHART" "$@" 2>&1); then
    echo "expected the render to fail: $*" >&2
    exit 1
  fi
  if ! grep -qF -- "$message" <<<"$output"; then
    echo "unexpected error for $*:" >&2
    echo "$output" >&2
    exit 1
  fi
  echo "fails as intended: $*"
}

echo "== invalid combinations"
expect_failure "replicaCount > 1 needs cluster.enabled=true" --set replicaCount=3
expect_failure "cluster.enabled=true needs config.metadata.backend=postgres" --set cluster.enabled=true
expect_failure "config.metadata.backend=postgres needs postgresql.url" --set config.metadata.backend=postgres
expect_failure "config.admin.enabled must stay true" --set config.admin.enabled=false
expect_failure "config.server.listen is managed by the chart" --set config.server.listen=0.0.0.0:8000
expect_failure "config.admin.token is a secret" --set config.admin.token=0123456789abcdef0
expect_failure "tracing.enabled=true needs tracing.endpoint" --set tracing.enabled=true
expect_failure "tls.server.enabled=true needs tls.server.secretName" --set tls.server.enabled=true
expect_failure "must exceed config.server.shutdown_grace_secs" --set terminationGracePeriodSeconds=30
expect_failure "secrets.masterKey must be the base64 encoding of exactly 32 bytes" --set secrets.masterKey=Zm9v

echo "== NetworkPolicy"
# A restricted S3 port must still admit the release's pods and its helm
# test pod (it checks /jtp/v1/health through the S3 Service).
if ! helm template ci "$CHART" -f "$CHART/ci/tls-ingress-values.yaml" -s templates/networkpolicy.yaml |
  grep -A8 -- '- port: s3' | grep -qF 'app.kubernetes.io/instance: ci'; then
  echo "networkPolicy.s3.from does not admit the release's own pods" >&2
  exit 1
fi
echo "restricted S3 port admits the release's pods"

echo "== stable pod template"
# Generated secrets differ on every render; the pod template (checksum
# annotations) must not, or every upgrade and GitOps sync rolls the pods.
for args in "" "-f $CHART/ci/cluster-tls-values.yaml"; do
  # shellcheck disable=SC2086
  a=$(helm template ci "$CHART" $args -s templates/statefulset.yaml)
  # shellcheck disable=SC2086
  b=$(helm template ci "$CHART" $args -s templates/statefulset.yaml)
  if [[ "$a" != "$b" ]]; then
    echo "the StatefulSet differs between two renders ($args):" >&2
    diff <(echo "$a") <(echo "$b") >&2 || true
    exit 1
  fi
done
echo "StatefulSet renders identically"

echo "== deployments/kubernetes"
if command -v kubectl >/dev/null; then
  kubectl kustomize deployments/kubernetes >"$OUT/kustomize.yaml"
elif command -v kustomize >/dev/null; then
  kustomize build deployments/kubernetes >"$OUT/kustomize.yaml"
else
  echo "kubectl/kustomize not installed; skipped"
  exit 0
fi
"${KUBECONFORM[@]}" "$OUT/kustomize.yaml"
