# Jafari Storage — plain Kubernetes manifests

A minimal kustomize base for **one standalone node** (SQLite metadata, one
50 GiB volume) in the `jafari-storage` namespace. It mirrors the defaults of
the Helm chart in [../helm/jafari-storage](../helm/jafari-storage/README.md),
which also covers clusters with PostgreSQL, TLS, Ingress, tracing,
ServiceMonitor, NetworkPolicy and generated secrets.

| File | Contents |
|---|---|
| `kustomization.yaml` | namespace, image tag, `config.toml` as a hashed ConfigMap |
| `namespace.yaml` | namespace with the `restricted` Pod Security Standard |
| `config.toml` | server configuration (keys: [config/default.toml](../../config/default.toml)) |
| `secret.yaml` | **placeholder** credentials: admin token, bootstrap owner key, optional master key |
| `statefulset.yaml` | one pod, probes on the admin port, non-root, read-only root file system |
| `services.yaml` | `jafari-storage` (S3 + JTP, 9000), `jafari-storage-admin` (9001), headless |

```bash
# 1. replace every CHANGE-ME value in secret.yaml (or create the Secret
#    jafari-storage-credentials another way and remove secret.yaml from
#    kustomization.yaml)
# 2. apply
kubectl apply -k deployments/kubernetes
kubectl -n jafari-storage rollout status statefulset/jafari-storage
kubectl -n jafari-storage port-forward svc/jafari-storage 9000:9000
```

Notes:

* Keep `replicas: 1`; SQLite metadata is single-node.
* Without a `master-key` in the Secret the server creates
  `/var/lib/jafari/data/keys/master.key` on the volume. Back it up.
* `enableServiceLinks: false` is required: Kubernetes would otherwise inject
  `JAFARI_STORAGE_*` variables that the server reads as unknown
  configuration keys.
* Change storage size, class or resources with kustomize patches in an
  overlay rather than editing these files.
