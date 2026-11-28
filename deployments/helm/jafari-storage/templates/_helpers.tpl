{{/* ---------------------------------------------------------------------
Names and labels
--------------------------------------------------------------------- */}}

{{- define "jafari-storage.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Full name, truncated to 52 characters: StatefulSet pods carry a
controller-revision-hash label of "<name>-<10 chars>" that must fit in 63.
*/}}
{{- define "jafari-storage.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 52 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 52 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 52 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{- define "jafari-storage.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "jafari-storage.selectorLabels" -}}
app.kubernetes.io/name: {{ include "jafari-storage.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: storage
{{- end }}

{{- define "jafari-storage.labels" -}}
helm.sh/chart: {{ include "jafari-storage.chart" . }}
{{ include "jafari-storage.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/part-of: jafari-storage
{{- end }}

{{- define "jafari-storage.headlessName" -}}
{{- printf "%s-headless" (include "jafari-storage.fullname" .) }}
{{- end }}

{{- define "jafari-storage.adminName" -}}
{{- printf "%s-admin" (include "jafari-storage.fullname" .) }}
{{- end }}

{{- define "jafari-storage.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "jafari-storage.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{- define "jafari-storage.secretName" -}}
{{- default (include "jafari-storage.fullname" .) .Values.secrets.existingSecret }}
{{- end }}

{{- define "jafari-storage.image" -}}
{{- if .Values.image.digest }}
{{- printf "%s@%s" .Values.image.repository .Values.image.digest }}
{{- else }}
{{- printf "%s:%s" .Values.image.repository (default .Chart.AppVersion .Values.image.tag) }}
{{- end }}
{{- end }}

{{- define "jafari-storage.adminScheme" -}}
{{- if .Values.tls.admin.enabled }}https{{ else }}http{{ end }}
{{- end }}

{{- define "jafari-storage.s3Scheme" -}}
{{- if .Values.tls.server.enabled }}https{{ else }}http{{ end }}
{{- end }}

{{- define "jafari-storage.clusterScheme" -}}
{{- if .Values.tls.cluster.enabled }}https{{ else }}http{{ end }}
{{- end }}

{{/* Fixed container paths and ports. */}}
{{- define "jafari-storage.dataDir" -}}/var/lib/jafari/data{{- end }}
{{- define "jafari-storage.configDir" -}}/etc/jafari{{- end }}
{{- define "jafari-storage.tlsDir" -}}/etc/jafari-storage/tls{{- end }}

{{/* ---------------------------------------------------------------------
Validation: fails the render with a clear message.
--------------------------------------------------------------------- */}}
{{- define "jafari-storage.validate" -}}
{{- $c := .Values.config | default dict }}
{{- $backend := dig "metadata" "backend" "sqlite" $c }}
{{- if and (not .Values.cluster.enabled) (gt (int .Values.replicaCount) 1) }}
{{- fail "replicaCount > 1 needs cluster.enabled=true: standalone mode keeps its metadata in SQLite on one volume and must run exactly one replica" }}
{{- end }}
{{- if and .Values.cluster.enabled (ne $backend "postgres") }}
{{- fail "cluster.enabled=true needs config.metadata.backend=postgres (one PostgreSQL database shared by every node) and postgresql.url or secrets.existingSecret" }}
{{- end }}
{{- if not (has $backend (list "sqlite" "postgres")) }}
{{- fail (printf "config.metadata.backend must be sqlite or postgres, not %q" $backend) }}
{{- end }}
{{- if and (eq $backend "postgres") (not .Values.secrets.existingSecret) (not .Values.postgresql.url) }}
{{- fail "config.metadata.backend=postgres needs postgresql.url (or secrets.existingSecret with the key secrets.keys.postgresUrl)" }}
{{- end }}
{{- if eq (dig "admin" "enabled" true $c | toString) "false" }}
{{- fail "config.admin.enabled must stay true: the probes, /metrics and helm test use the admin listener" }}
{{- end }}
{{- $managed := list
  (list "server" "listen") (list "server" "tls")
  (list "admin" "listen") (list "admin" "tls")
  (list "storage" "data_dir")
  (list "cluster" "enabled") (list "cluster" "node_id") (list "cluster" "listen")
  (list "cluster" "advertise_url") (list "cluster" "tls") (list "cluster" "ca_file") }}
{{- range $managed }}
{{- $section := index . 0 }}
{{- $key := index . 1 }}
{{- if and (hasKey $c $section) (kindIs "map" (index $c $section)) (hasKey (index $c $section) $key) }}
{{- fail (printf "config.%s.%s is managed by the chart; see the comments in values.yaml (tls.*, cluster.*, persistence)" $section $key) }}
{{- end }}
{{- end }}
{{- $secretKeys := list
  (list "admin" "token") (list "security" "master_key") (list "metadata" "postgres_url")
  (list "cluster" "secret") (list "bootstrap" "root_access_key") (list "bootstrap" "root_secret_key")
  (list "search" "http_api_key") }}
{{- range $secretKeys }}
{{- $section := index . 0 }}
{{- $key := index . 1 }}
{{- if and (hasKey $c $section) (kindIs "map" (index $c $section)) (hasKey (index $c $section) $key) }}
{{- fail (printf "config.%s.%s is a secret and must not be rendered into the ConfigMap: use the secrets.* / postgresql.url values or secrets.existingSecret" $section $key) }}
{{- end }}
{{- end }}
{{- if hasKey (dig "encryption" "vault" dict $c) "token" }}
{{- fail "config.encryption.vault.token is a secret: use secrets.vaultToken or secrets.existingSecret" }}
{{- end }}
{{- if hasKey $c "bootstrap" }}
{{- fail "config.bootstrap is managed through secrets.bootstrap (credentials are secrets)" }}
{{- end }}
{{- if hasKey $c "telemetry" }}
{{- fail "config.telemetry is rendered from the tracing.* values" }}
{{- end }}
{{- $shutdown := int (dig "server" "shutdown_grace_secs" 30 $c) }}
{{- if and (not (kindIs "invalid" .Values.terminationGracePeriodSeconds)) (le (int .Values.terminationGracePeriodSeconds) $shutdown) }}
{{- fail (printf "terminationGracePeriodSeconds (%d) must exceed config.server.shutdown_grace_secs (%d)" (int .Values.terminationGracePeriodSeconds) $shutdown) }}
{{- end }}
{{- range $plane := list "server" "admin" "cluster" }}
{{- $t := index $.Values.tls $plane }}
{{- if and $t.enabled (not $t.secretName) }}
{{- fail (printf "tls.%s.enabled=true needs tls.%s.secretName (a kubernetes.io/tls Secret)" $plane $plane) }}
{{- end }}
{{- end }}
{{- if and .Values.tls.cluster.enabled (not .Values.cluster.enabled) }}
{{- fail "tls.cluster.enabled=true needs cluster.enabled=true" }}
{{- end }}
{{- if .Values.tracing.enabled }}
{{- if not .Values.tracing.endpoint }}
{{- fail "tracing.enabled=true needs tracing.endpoint (OTLP collector base URL, e.g. http://otel-collector:4318)" }}
{{- end }}
{{- if not (has .Values.tracing.protocol (list "grpc" "http/protobuf")) }}
{{- fail "tracing.protocol must be grpc or http/protobuf" }}
{{- end }}
{{- end }}
{{- $s := .Values.secrets }}
{{- if and $s.adminToken (lt (len $s.adminToken) 16) }}
{{- fail "secrets.adminToken must be at least 16 characters" }}
{{- end }}
{{- if and $s.bootstrap.accessKey (not (regexMatch "^[A-Za-z0-9]{3,128}$" $s.bootstrap.accessKey)) }}
{{- fail "secrets.bootstrap.accessKey must be 3-128 ASCII letters or digits" }}
{{- end }}
{{- if and $s.bootstrap.secretKey (or (lt (len $s.bootstrap.secretKey) 8) (gt (len $s.bootstrap.secretKey) 128)) }}
{{- fail "secrets.bootstrap.secretKey must be 8-128 characters" }}
{{- end }}
{{- if and $s.masterKey (ne (len (b64dec $s.masterKey)) 32) }}
{{- fail "secrets.masterKey must be the base64 encoding of exactly 32 bytes (openssl rand -base64 32)" }}
{{- end }}
{{- if and $s.clusterSecret (lt (len $s.clusterSecret) 32) }}
{{- fail "secrets.clusterSecret must be at least 32 characters" }}
{{- end }}
{{- if and (dig "encryption" "enabled" false $c) (eq (dig "encryption" "provider" "local" $c) "vault") (not $s.existingSecret) (not $s.vaultToken) }}
{{- fail "config.encryption.provider=vault needs secrets.vaultToken (or secrets.existingSecret)" }}
{{- end }}
{{- end }}

{{/* ---------------------------------------------------------------------
config.toml
--------------------------------------------------------------------- */}}

{{/* The effective configuration: values.config plus the keys the chart manages. */}}
{{- define "jafari-storage.configDict" -}}
{{- $c := deepCopy (.Values.config | default dict) }}
{{- $_ := unset $c "extra" }}
{{- $tlsDir := include "jafari-storage.tlsDir" . }}
{{- $managed := dict
  "server" (dict "listen" "0.0.0.0:9000")
  "admin" (dict "enabled" true "listen" "0.0.0.0:9001")
  "storage" (dict "data_dir" (include "jafari-storage.dataDir" .))
  "cluster" (dict "listen" "0.0.0.0:9100") }}
{{- range $plane := list "server" "admin" "cluster" }}
{{- $t := index $.Values.tls $plane }}
{{- if $t.enabled }}
{{- $tls := dict "enabled" true
  "cert_file" (printf "%s/%s/tls.crt" $tlsDir $plane)
  "key_file" (printf "%s/%s/tls.key" $tlsDir $plane)
  "min_version" (toString $t.minVersion)
  "reload_interval_secs" $t.reloadIntervalSecs }}
{{- $_ := set (index $managed $plane) "tls" $tls }}
{{- end }}
{{- end }}
{{- if and .Values.tls.cluster.enabled .Values.tls.cluster.useCa }}
{{- $_ := set $managed.cluster "ca_file" (printf "%s/cluster/ca.crt" $tlsDir) }}
{{- end }}
{{- if .Values.tracing.enabled }}
{{- $t := .Values.tracing }}
{{- $tel := dict "enabled" true "endpoint" $t.endpoint "protocol" $t.protocol
  "trust_client_context" $t.trustClientContext }}
{{- if $t.serviceName }}{{ $_ := set $tel "service_name" $t.serviceName }}{{ end }}
{{- if not (kindIs "invalid" $t.sampleRatio) }}{{ $_ := set $tel "sample_ratio" $t.sampleRatio }}{{ end }}
{{- if not (kindIs "invalid" $t.timeoutSecs) }}{{ $_ := set $tel "timeout_secs" $t.timeoutSecs }}{{ end }}
{{- if $t.caFile }}{{ $_ := set $tel "ca_file" $t.caFile }}{{ end }}
{{- if not (kindIs "invalid" $t.maxQueueSize) }}{{ $_ := set $tel "max_queue_size" $t.maxQueueSize }}{{ end }}
{{- if not (kindIs "invalid" $t.maxExportBatchSize) }}{{ $_ := set $tel "max_export_batch_size" $t.maxExportBatchSize }}{{ end }}
{{- if not (kindIs "invalid" $t.scheduledDelayMs) }}{{ $_ := set $tel "scheduled_delay_ms" $t.scheduledDelayMs }}{{ end }}
{{- if $t.resourceAttributes }}{{ $_ := set $tel "resource_attributes" $t.resourceAttributes }}{{ end }}
{{- $_ := set $managed "telemetry" $tel }}
{{- end }}
{{- toYaml (mustMergeOverwrite $c $managed) }}
{{- end }}

{{/* A TOML key: bare when possible, quoted otherwise. */}}
{{- define "jafari-storage.toml.key" -}}
{{- if regexMatch "^[A-Za-z0-9_-]+$" . }}{{ . }}{{ else }}{{ toJson . }}{{ end }}
{{- end }}

{{/*
A TOML value. YAML numbers arrive as float64: integral ones are written as
integers (the server's integer keys reject floats; its float keys accept
integers).
*/}}
{{- define "jafari-storage.toml.value" -}}
{{- $v := . }}
{{- if kindIs "bool" $v }}{{ $v }}
{{- else if kindIs "string" $v }}{{ toJson $v }}
{{- else if or (kindIs "float64" $v) (kindIs "float32" $v) }}
{{- if eq (float64 (int64 $v)) (float64 $v) }}{{ int64 $v }}{{ else }}{{ $v }}{{ end }}
{{- else if or (kindIs "int" $v) (kindIs "int64" $v) (kindIs "int32" $v) (kindIs "uint64" $v) }}{{ $v }}
{{- else if kindIs "slice" $v }}
{{- $items := list }}
{{- range $v }}
{{- if or (kindIs "map" .) (kindIs "slice" .) (kindIs "invalid" .) }}
{{- fail "config: arrays may only hold strings, numbers and booleans" }}
{{- end }}
{{- $items = append $items (include "jafari-storage.toml.value" .) }}
{{- end }}
{{- printf "[%s]" (join ", " $items) }}
{{- else }}
{{- fail (printf "config: unsupported value %v (%s)" $v (kindOf $v)) }}
{{- end }}
{{- end }}

{{/*
A TOML table: header, scalar keys, then sub-tables separated by blank lines.
The header is omitted for tables that only hold sub-tables (implicit in TOML).
Arguments: table, path ("" for the root).
*/}}
{{- define "jafari-storage.toml.table" -}}
{{- $path := .path }}
{{- $lines := list }}
{{- range $k, $v := .table }}
{{- if not (or (kindIs "map" $v) (kindIs "invalid" $v)) }}
{{- $lines = append $lines (printf "%s = %s" (include "jafari-storage.toml.key" $k) (include "jafari-storage.toml.value" $v)) }}
{{- end }}
{{- end }}
{{- $blocks := list }}
{{- if and $path (or $lines (empty .table)) }}
{{- $blocks = append $blocks (printf "[%s]\n%s" $path (join "\n" $lines) | trim) }}
{{- end }}
{{- range $k, $v := .table }}
{{- if kindIs "map" $v }}
{{- $sub := include "jafari-storage.toml.key" $k }}
{{- if $path }}{{ $sub = printf "%s.%s" $path $sub }}{{ end }}
{{- $child := include "jafari-storage.toml.table" (dict "table" $v "path" $sub) | trim }}
{{- if $child }}{{ $blocks = append $blocks $child }}{{ end }}
{{- end }}
{{- end }}
{{- join "\n\n" $blocks }}
{{- end }}

{{- define "jafari-storage.configToml" -}}
# Rendered by the jafari-storage Helm chart. Secrets come from the
# environment (JAFARI_*), never from this file.

{{ include "jafari-storage.toml.table" (dict "table" (include "jafari-storage.configDict" . | fromYaml) "path" "") }}
{{- with .Values.config.extra }}

# config.extra
{{ . }}
{{- end }}
{{- end }}

{{/* ---------------------------------------------------------------------
Secret data (chart-managed Secret). Values: explicit > existing > generated.
--------------------------------------------------------------------- */}}
{{- define "jafari-storage.secretData" -}}
{{- $s := .Values.secrets }}
{{- $k := $s.keys }}
{{- $old := dict }}
{{- $existing := lookup "v1" "Secret" .Release.Namespace (include "jafari-storage.fullname" .) }}
{{- if and $existing (hasKey $existing "data") }}{{ $old = $existing.data | default dict }}{{ end }}
{{- $data := dict }}
{{- /* admin token */}}
{{- if $s.adminToken }}{{ $_ := set $data $k.adminToken ($s.adminToken | b64enc) }}
{{- else if hasKey $old $k.adminToken }}{{ $_ := set $data $k.adminToken (index $old $k.adminToken) }}
{{- else if $s.generate }}{{ $_ := set $data $k.adminToken (randAlphaNum 40 | b64enc) }}
{{- end }}
{{- /* bootstrap owner key */}}
{{- if $s.bootstrap.enabled }}
{{- if $s.bootstrap.accessKey }}{{ $_ := set $data $k.rootAccessKey ($s.bootstrap.accessKey | b64enc) }}
{{- else if hasKey $old $k.rootAccessKey }}{{ $_ := set $data $k.rootAccessKey (index $old $k.rootAccessKey) }}
{{- else if $s.generate }}{{ $_ := set $data $k.rootAccessKey (printf "JS%s" (randAlphaNum 18 | upper) | b64enc) }}
{{- end }}
{{- if $s.bootstrap.secretKey }}{{ $_ := set $data $k.rootSecretKey ($s.bootstrap.secretKey | b64enc) }}
{{- else if hasKey $old $k.rootSecretKey }}{{ $_ := set $data $k.rootSecretKey (index $old $k.rootSecretKey) }}
{{- else if $s.generate }}{{ $_ := set $data $k.rootSecretKey (randAlphaNum 40 | b64enc) }}
{{- end }}
{{- end }}
{{- /* master key: never dropped once it exists */}}
{{- if $s.masterKey }}{{ $_ := set $data $k.masterKey ($s.masterKey | b64enc) }}
{{- else if hasKey $old $k.masterKey }}{{ $_ := set $data $k.masterKey (index $old $k.masterKey) }}
{{- else if and .Values.cluster.enabled $s.generate }}{{ $_ := set $data $k.masterKey (randBytes 32 | b64enc) }}
{{- end }}
{{- /* cluster secret */}}
{{- if $s.clusterSecret }}{{ $_ := set $data $k.clusterSecret ($s.clusterSecret | b64enc) }}
{{- else if hasKey $old $k.clusterSecret }}{{ $_ := set $data $k.clusterSecret (index $old $k.clusterSecret) }}
{{- else if and .Values.cluster.enabled $s.generate }}{{ $_ := set $data $k.clusterSecret (randAlphaNum 48 | b64enc) }}
{{- end }}
{{- with .Values.postgresql.url }}{{ $_ := set $data $k.postgresUrl (. | b64enc) }}{{ end }}
{{- with $s.vaultToken }}{{ $_ := set $data $k.vaultToken (. | b64enc) }}{{ end }}
{{- with $s.searchApiKey }}{{ $_ := set $data $k.searchApiKey (. | b64enc) }}{{ end }}
{{- if and .Values.tracing.enabled .Values.tracing.headers }}
{{- $pairs := list }}
{{- range $name, $value := .Values.tracing.headers }}
{{- /* OTEL_EXPORTER_OTLP_HEADERS: comma-separated name=value, values percent-encoded */}}
{{- $enc := toString $value | replace "%" "%25" | replace "," "%2C" | replace " " "%20" }}
{{- $pairs = append $pairs (printf "%s=%s" $name $enc) }}
{{- end }}
{{- $_ := set $data $k.otlpHeaders (join "," $pairs | b64enc) }}
{{- end }}
{{- toYaml $data }}
{{- end }}
