# Jafari Storage Helm chart

Deploys [Jafari Storage](../../../README.md), a self-hosted S3-compatible
object store, on Kubernetes (1.25+) with Helm 3 or 4.

* **Standalone** (default): one pod, SQLite metadata and blobs on one
  PersistentVolume. `replicaCount` must stay 1.
* **Cluster** (`cluster.enabled=true`): N pods sharing an external
  PostgreSQL metadata store, each keeping blob copies on its own volume;
  replication, self-healing and placement are described in
  [ARCHITECTURE.md §11](../../../ARCHITECTURE.md#11-scale-out-stage-5).

What the chart creates: a StatefulSet (`podManagementPolicy: Parallel`), a
ConfigMap with `config.toml`, a Secret (unless `secrets.existingSecret`),
three Services (S3 on 9000, admin on 9001, headless for pod DNS and the
cluster port 9100), a ServiceAccount without an API token, and optionally
Ingresses, a ServiceMonitor, a PodDisruptionBudget, a NetworkPolicy and a
`helm test` pod.

The chart is not published to a chart repository yet; install it from a
checkout of the repository.

## Install

### Standalone

```bash
helm install storage deployments/helm/jafari-storage \
  --namespace storage --create-namespace \
  --set persistence.size=200Gi

kubectl -n storage rollout status statefulset/storage-jafari-storage
helm test storage -n storage
```

The chart generates an admin token and a bootstrap owner key once and keeps
them across upgrades (`lookup`). Read them with the commands printed by the
install notes, e.g.

```bash
kubectl -n storage get secret storage-jafari-storage -o jsonpath='{.data.root-access-key}' | base64 -d
kubectl -n storage get secret storage-jafari-storage -o jsonpath='{.data.root-secret-key}' | base64 -d
kubectl -n storage port-forward svc/storage-jafari-storage 9000:9000
aws --endpoint-url http://127.0.0.1:9000 s3 mb s3://demo
```

In standalone mode the server creates the master key as
`/var/lib/jafari/data/keys/master.key` on the data volume unless
`secrets.masterKey` is set. **Back it up**: it seals access-key secrets and,
with local encryption at rest, the encryption keys.

### Cluster with an external PostgreSQL

Create the credentials yourself (or with your secret manager), so that
nothing depends on Helm's `lookup`:

```bash
kubectl create namespace storage
kubectl -n storage create secret generic jafari-storage-credentials \
  --from-literal=admin-token="$(openssl rand -hex 24)" \
  --from-literal=root-access-key="JS$(openssl rand -hex 9 | tr a-f A-F)" \
  --from-literal=root-secret-key="$(openssl rand -hex 20)" \
  --from-literal=master-key="$(openssl rand -base64 32)" \
  --from-literal=cluster-secret="$(openssl rand -hex 32)" \
  --from-literal=postgres-url='postgres://jafari:PASSWORD@postgres.db.svc:5432/jafari'

helm install storage deployments/helm/jafari-storage -n storage \
  --set replicaCount=3 \
  --set cluster.enabled=true \
  --set config.metadata.backend=postgres \
  --set secrets.existingSecret=jafari-storage-credentials \
  --set config.cluster.replicas=2 \
  --set config.cluster.write_quorum=2
```

`write_quorum` is the number of copies made before a write is
acknowledged. With the default of 1, the second copy is made by the next
replication pass (about a minute later); an object written in that window
cannot be read while the node holding its only copy is down. Set it to
`config.cluster.replicas` so that every acknowledged write survives the
loss of one pod (writes then need that many live nodes).

Every pod gets `JAFARI_CLUSTER__NODE_ID` = its pod name and
`JAFARI_CLUSTER__ADVERTISE_URL=http://<pod>.<release>-jafari-storage-headless.<namespace>.svc.<clusterDomain>:9100`.
Node ids must never change, so do not rename the release. The PostgreSQL
user needs to create tables in its database (migrations run on start).
Without `existingSecret`, `postgresql.url` is stored in the chart-managed
Secret and the master key and cluster secret are generated once.

A standalone release can be switched to cluster mode later only with a
PostgreSQL database that holds its metadata (the chart does not migrate
SQLite metadata) and the same master key: put the contents of
`keys/master.key` from the data volume into `secrets.masterKey` (or the
existing Secret) first.

### Tracing to an OpenTelemetry collector

```bash
helm upgrade --install storage deployments/helm/jafari-storage -n storage \
  --set tracing.enabled=true \
  --set tracing.endpoint=http://otel-collector.observability.svc:4318 \
  --set tracing.protocol=http/protobuf \
  --set-json tracing.sampleRatio=0.2 \
  --set tracing.headers.authorization='Bearer TOKEN'
```

This renders a `[telemetry]` section, stores the headers in the Secret
(injected as `OTEL_EXPORTER_OTLP_HEADERS`, values percent-encoded) and adds
`k8s.pod.name`, `k8s.pod.uid`, `k8s.namespace.name`, `k8s.node.name`,
`k8s.statefulset.name` and `k8s.container.name` through
`OTEL_RESOURCE_ATTRIBUTES` (downward API). With `secrets.existingSecret`,
put `name=value,name2=value2` under the key `otlp-headers`
(`secrets.keys.otlpHeaders`) instead of using `tracing.headers`.

### TLS with cert-manager

Issue certificates into `kubernetes.io/tls` Secrets and point the chart at
them; the server re-reads renewed files every `reloadIntervalSecs`.

```yaml
apiVersion: cert-manager.io/v1
kind: Certificate
metadata:
  name: s3-example-com
  namespace: storage
spec:
  secretName: s3-example-com-tls
  dnsNames: [s3.example.com, storage-jafari-storage.storage.svc]
  issuerRef: { kind: ClusterIssuer, name: letsencrypt }
---
# Cluster port: one certificate for every pod, trusted through ca.crt.
apiVersion: cert-manager.io/v1
kind: Certificate
metadata:
  name: jafari-storage-cluster
  namespace: storage
spec:
  secretName: jafari-storage-cluster-tls
  dnsNames: ["*.storage-jafari-storage-headless.storage.svc.cluster.local"]
  issuerRef: { kind: Issuer, name: internal-ca }   # a CA issuer
```

```bash
helm upgrade --install storage deployments/helm/jafari-storage -n storage \
  --set tls.server.enabled=true --set tls.server.secretName=s3-example-com-tls \
  --set tls.admin.enabled=true --set tls.admin.secretName=s3-example-com-tls
  # cluster mode: --set tls.cluster.enabled=true --set tls.cluster.secretName=jafari-storage-cluster-tls
```

With `tls.admin.enabled` the probes use HTTPS (kubelet does not verify the
certificate) and the ServiceMonitor scrapes with `scheme: https`
(`insecureSkipVerify: true` unless `metrics.serviceMonitor.tlsConfig` is
set). With `tls.cluster.enabled` the advertise URLs switch to `https://` and
`cluster.ca_file` points at the Secret's `ca.crt` (`tls.cluster.useCa`).

### Ingress

S3 clients must use **path-style** addressing through an Ingress
(`forcePathStyle: true`, `addressing_style: "path"`). Uploads need large
bodies and long timeouts; for ingress-nginx:

```yaml
ingress:
  enabled: true
  className: nginx
  annotations:
    nginx.ingress.kubernetes.io/proxy-body-size: "0"
    nginx.ingress.kubernetes.io/proxy-request-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-read-timeout: "3600"
    nginx.ingress.kubernetes.io/proxy-send-timeout: "3600"
    # with tls.server.enabled:
    # nginx.ingress.kubernetes.io/backend-protocol: HTTPS
  hosts:
    - host: s3.example.com
      paths: [{ path: /, pathType: Prefix }]
  tls:
    - secretName: s3-example-com-ingress-tls
      hosts: [s3.example.com]
config:
  server:
    trust_forwarded_for: true   # only when every request passes the proxy
```

`adminIngress` publishes the console and admin API; it is off by default
and risky (the admin API is protected by the bearer token only, and
`/metrics` and `/health` need no token). Restrict it at the proxy.

## Configuration

`config` mirrors the server's TOML file: its keys are the section and key
names of [config/default.toml](../../../config/default.toml) (snake_case),
rendered into `/etc/jafari/config.toml`. Any key from that file can be set:

```yaml
config:
  limits:
    per_key_requests_per_second: 200
  governor:
    transfer:
      max_concurrent_uploads: 256
  maintenance:
    scrub_yield_load: 0.25
```

* Unknown keys make the server refuse to start (`deny_unknown_fields`).
* Use a values file or `--set-json` for fractional numbers: `--set` keeps
  `0.25` as a string, which the server rejects.
* `null` drops a key from the file (server default applies).
* `config.extra` is appended verbatim; use it only for tables the chart
  does not render (a TOML table may appear once).
* Managed by the chart (setting them fails the render): `server.listen`,
  `server.tls`, `admin.enabled`, `admin.listen` (always `0.0.0.0:9001`
  inside the pod; exposure is controlled by the Services and the
  NetworkPolicy), `admin.tls`, `storage.data_dir`
  (`/var/lib/jafari/data`), `cluster.enabled`, `cluster.node_id`,
  `cluster.listen`, `cluster.advertise_url`, `cluster.tls`,
  `cluster.ca_file`, and the `telemetry` section (from `tracing`).
* Secrets are refused in `config` and go through `secrets`, `postgresql.url`
  or `secrets.existingSecret`; they reach the server as `JAFARI_*`
  environment variables (`secretKeyRef`).

Environment variables override the file: `extraEnv` with
`JAFARI_<SECTION>__<KEY>` works for one-off overrides.

### Secrets

| Secret key (`secrets.keys.*`) | Environment variable | Chart-managed source | Referenced |
|---|---|---|---|
| `admin-token` | `JAFARI_ADMIN__TOKEN` | `secrets.adminToken`, else generated (40 chars) | always (optional with `existingSecret`) |
| `root-access-key` / `root-secret-key` | `JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY` / `..._SECRET_KEY` | `secrets.bootstrap.*`, else generated | `secrets.bootstrap.enabled` |
| `master-key` | `JAFARI_SECURITY__MASTER_KEY` | `secrets.masterKey`; generated in cluster mode | required in cluster mode, optional standalone |
| `cluster-secret` | `JAFARI_CLUSTER__SECRET` | `secrets.clusterSecret`, else generated (48 chars) | cluster mode (required) |
| `postgres-url` | `JAFARI_METADATA__POSTGRES_URL` | `postgresql.url` | `config.metadata.backend=postgres` (required) |
| `vault-token` | `JAFARI_ENCRYPTION__VAULT__TOKEN` | `secrets.vaultToken` | encryption with provider `vault` (required) |
| `search-http-api-key` | `JAFARI_SEARCH__HTTP_API_KEY` | `secrets.searchApiKey` | when present (optional with `existingSecret`) |
| `otlp-headers` | `OTEL_EXPORTER_OTLP_HEADERS` | `tracing.headers` | `tracing.enabled` (optional with `existingSecret`) |

Generated values are created once and read back with `lookup` on every
upgrade; an existing master key is never dropped. `lookup` returns nothing
in `helm template`, `--dry-run` and GitOps tools that render offline (Argo
CD), which would generate new values on every render: set the values
explicitly or use `secrets.existingSecret` there. The chart-managed Secret
carries `helm.sh/resource-policy: keep` (`secrets.keep`) so `helm
uninstall` does not delete the master key; a later install with the same
release name adopts it again.

### Probes

The admin listener must stay enabled: liveness (`/health/live`), readiness
(`/health/ready`: metadata ping and storage capacity) and startup
(`/health/live`) probes, `/metrics` and `helm test` use it, so the chart
refuses `config.admin.enabled=false`. Start-up recovery runs before the
listeners bind; the startup probe allows `failureThreshold x periodSeconds`
(15 minutes by default) before the liveness probe takes over.

### Security

Pods run as uid/gid 10001 (`jafari` in the image) with `runAsNonRoot`,
`readOnlyRootFilesystem`, no privilege escalation, all capabilities
dropped and the `RuntimeDefault` seccomp profile (restricted Pod Security
Standard). `/tmp` is an emptyDir; Media Engine scratch files live under the
data volume. Under `RuntimeDefault` seccomp the media tools usually cannot
create user namespaces, so the server runs them without network isolation
(it probes this at start); use the NetworkPolicy to limit egress instead.
Service links are disabled (`enableServiceLinks: false`): Kubernetes would
otherwise inject variables such as `JAFARI_STORAGE_SERVICE_HOST`, which the
server reads as unknown `JAFARI_*` configuration keys and refuses to start.

## Values

| Key | Type | Default | Description |
|---|---|---|---|
| `nameOverride` | string | `""` | Replaces the chart name in resource names. |
| `fullnameOverride` | string | `""` | Full resource name (truncated to 52 characters). |
| `image` | object | `ghcr.io/startupjafari/jafari-storage`, tag = appVersion, `IfNotPresent` | `repository`, `tag`, `digest` (wins over tag), `pullPolicy`. |
| `imagePullSecrets` | list | `[]` | Pull secrets for the server and test images. |
| `replicaCount` | int | `1` | Pods; must be 1 unless `cluster.enabled`. |
| `clusterDomain` | string | `cluster.local` | DNS suffix used in the cluster advertise URL. |
| `config` | object | see values.yaml | Server configuration rendered into `config.toml` (keys of config/default.toml); `config.extra` is appended verbatim. |
| `secrets` | object | chart-managed, `generate: true`, `keep: true` | Secret handling: `existingSecret`, `keys.*`, `generate`, `keep`, `adminToken`, `bootstrap.{enabled,accessKey,secretKey}`, `masterKey`, `clusterSecret`, `vaultToken`, `searchApiKey`, `annotations`. |
| `postgresql` | object | `{url: ""}` | External PostgreSQL URL for `config.metadata.backend=postgres`. |
| `cluster` | object | `{enabled: false, zoneFromPodLabel: ""}` | Cluster mode; `zoneFromPodLabel` takes each pod's zone from one of its labels. |
| `tracing` | object | `enabled: false`, `protocol: http/protobuf`, `sampleRatio: 0.1` | OpenTelemetry: `endpoint`, `protocol`, `serviceName`, `sampleRatio`, `timeoutSecs`, `caFile`, `trustClientContext`, `maxQueueSize`, `maxExportBatchSize`, `scheduledDelayMs`, `headers` (secret), `resourceAttributes`, `kubernetesAttributes`. |
| `tls` | object | all disabled | `server`, `admin`, `cluster`: `enabled`, `secretName`, `minVersion`, `reloadIntervalSecs`; `cluster.useCa`. |
| `service` | object | `ClusterIP`, port `9000` | S3/JTP Service: `type`, `port`, `nodePort`, `annotations`, `labels`, `loadBalancerIP`, `loadBalancerSourceRanges`, `externalTrafficPolicy`, `sessionAffinity`. |
| `adminService` | object | `ClusterIP`, port `9001` | Admin Service: `type`, `port`, `nodePort`, `annotations`, `labels`, `loadBalancerSourceRanges`. |
| `headlessService` | object | `{annotations: {}}` | Headless Service (always created). |
| `ingress` | object | disabled | S3 Ingress: `className`, `annotations`, `labels`, `hosts[].paths[]`, `tls`. |
| `adminIngress` | object | disabled | Console/admin Ingress (risky, see above). |
| `persistence` | object | enabled, `ReadWriteOnce`, `50Gi` | `enabled`, `storageClass` (`-` = none), `accessModes`, `size`, `annotations`, `labels`, `retentionPolicy`, `emptyDir.{medium,sizeLimit}` when disabled. |
| `tmpVolume` | object | `sizeLimit: 1Gi` | emptyDir at `/tmp`. |
| `podManagementPolicy` | string | `Parallel` | StatefulSet pod management policy. |
| `updateStrategy` | object | `RollingUpdate` | StatefulSet update strategy. |
| `terminationGracePeriodSeconds` | int/null | `null` (= shutdown_grace_secs + preStopSleepSeconds + 10 = 45) | Must exceed `config.server.shutdown_grace_secs`. |
| `preStopSleepSeconds` | int | `5` | Sleep before SIGTERM so endpoints drain; 0 disables. |
| `resources` | object | requests `250m` / `512Mi` | Container resources (leave memory for Media Engine tools when setting limits). |
| `podSecurityContext` | object | uid/gid/fsGroup 10001, `OnRootMismatch`, `RuntimeDefault` | Pod security context. |
| `securityContext` | object | read-only root, no escalation, drop `ALL` | Container security context. |
| `startupProbe` | object | enabled, 10s x 90 | `enabled`, `periodSeconds`, `timeoutSeconds`, `failureThreshold`. |
| `livenessProbe` | object | enabled, 10s x 6 | Same keys. |
| `readinessProbe` | object | enabled, 10s x 3 | Same keys plus `successThreshold`. |
| `serviceAccount` | object | created, no token | `create`, `name`, `annotations`, `automountServiceAccountToken`. |
| `podAnnotations` | object | `{}` | Extra pod annotations. |
| `podLabels` | object | `{}` | Extra pod labels. |
| `priorityClassName` | string | `""` | Pod priority class. |
| `nodeSelector` | object | `{}` | Node selector. |
| `tolerations` | list | `[]` | Tolerations. |
| `affinity` | object | `{}` | Affinity (templated). |
| `topologySpreadConstraints` | list | `[]` | Topology spread constraints (templated). |
| `runtimeClassName` | string | `""` | Runtime class. |
| `hostAliases` | list | `[]` | Host aliases. |
| `dnsConfig` | object | `{}` | Pod DNS config. |
| `extraEnv` | list | `[]` | Extra environment variables (templated). |
| `extraEnvFrom` | list | `[]` | Extra `envFrom` sources (templated). |
| `extraVolumes` | list | `[]` | Extra pod volumes (templated). |
| `extraVolumeMounts` | list | `[]` | Extra mounts in the server container (templated). |
| `initContainers` | list | `[]` | Init containers (templated). |
| `sidecars` | list | `[]` | Additional containers (templated). |
| `podDisruptionBudget` | object | `enabled: null` (= when replicaCount > 1), `maxUnavailable: 1` | `enabled`, `maxUnavailable`, `minAvailable` (wins when set). |
| `metrics.serviceMonitor` | object | disabled | Prometheus Operator ServiceMonitor for `/metrics` on the admin Service: `namespace`, `labels`, `annotations`, `interval`, `scrapeTimeout`, `honorLabels`, `relabelings`, `metricRelabelings`, `tlsConfig`. |
| `networkPolicy` | object | disabled | `s3.from` (empty = anyone; when set, the release's pods and the test pod are added), `admin.from` (own pods and the test pod always allowed), `egress.allowAll` (default true) and `egress.extra` (with allowAll=false, DNS and the release's pods are allowed). |
| `tests` | object | enabled, `curlimages/curl:8.23.0` | `helm test` pod: `enabled`, `image.{repository,tag,pullPolicy}`, `resources`. |

## Development

```bash
scripts/helm-check.sh   # helm lint + template + kubeconform for every ci/*-values.yaml
scripts/kind-smoke.sh   # install into a kind cluster: standalone + 3-pod cluster (DEVELOPMENT.md)
```

`ci/*-values.yaml` hold the combinations CI renders (cluster with an
existing Secret, cluster with TLS/Vault/restricted egress, tracing, TLS with
Ingress/ServiceMonitor/NetworkPolicy and no persistence).
