//! OpenTelemetry tracing export (`[telemetry]`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::bail;
use serde::{Deserialize, Serialize};

use super::Secret;

/// OTLP trace export. Off by default. Unset keys fall back to the standard
/// `OTEL_*` variables, then to the OpenTelemetry defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetryConfig {
    pub enabled: bool,
    /// Collector base URL, e.g. `http://otel-collector:4318` (`/v1/traces`
    /// is appended for HTTP). Default: `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
    /// / `OTEL_EXPORTER_OTLP_ENDPOINT`, else `http://localhost:4318`.
    pub endpoint: Option<String>,
    /// `http/protobuf` or `grpc`. Default: `OTEL_EXPORTER_OTLP_PROTOCOL`,
    /// else `http/protobuf`.
    pub protocol: Option<String>,
    /// Default: `OTEL_SERVICE_NAME`, else `jafari-storage`.
    pub service_name: Option<String>,
    /// Share of new traces sampled (0.0–1.0); requests that arrive with a
    /// `traceparent` follow the caller's decision. Default:
    /// `OTEL_TRACES_SAMPLER` / `OTEL_TRACES_SAMPLER_ARG`, else every trace.
    pub sample_ratio: Option<f64>,
    /// Export timeout. Default: `OTEL_EXPORTER_OTLP_TIMEOUT`, else 10 s.
    pub timeout_secs: Option<u64>,
    /// Extra CA certificate (PEM) for an `https` collector.
    pub ca_file: Option<PathBuf>,
    /// Continue traces from a `traceparent` sent by S3/JTP clients. The
    /// admin and cluster listeners always do. Off: every data-plane request
    /// starts a new trace (clients cannot force sampling).
    pub trust_client_context: bool,
    /// Spans buffered for export; more are dropped. Default:
    /// `OTEL_BSP_MAX_QUEUE_SIZE`, else 2048.
    pub max_queue_size: Option<usize>,
    /// Default: `OTEL_BSP_MAX_EXPORT_BATCH_SIZE`, else 512.
    pub max_export_batch_size: Option<usize>,
    /// Default: `OTEL_BSP_SCHEDULE_DELAY`, else 5000.
    pub scheduled_delay_ms: Option<u64>,
    /// Request headers / gRPC metadata for the collector (credentials).
    /// Prefer `JAFARI_TELEMETRY__HEADERS__<NAME>` or
    /// `OTEL_EXPORTER_OTLP_HEADERS`.
    pub headers: BTreeMap<String, Secret>,
    /// Merged over `OTEL_RESOURCE_ATTRIBUTES`.
    pub resource_attributes: BTreeMap<String, String>,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            protocol: None,
            service_name: None,
            sample_ratio: None,
            timeout_secs: None,
            ca_file: None,
            trust_client_context: true,
            max_queue_size: None,
            max_export_batch_size: None,
            scheduled_delay_ms: None,
            headers: BTreeMap::new(),
            resource_attributes: BTreeMap::new(),
        }
    }
}

impl TelemetryConfig {
    fn protocol(&self) -> anyhow::Result<Option<storage_telemetry::Protocol>> {
        self.protocol
            .as_deref()
            .map(|raw| {
                storage_telemetry::Protocol::parse(raw).ok_or_else(|| {
                    anyhow::anyhow!("telemetry.protocol must be 'http/protobuf' or 'grpc'")
                })
            })
            .transpose()
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        self.protocol()?;
        if let Some(ratio) = self.sample_ratio
            && !(0.0..=1.0).contains(&ratio)
        {
            bail!("telemetry.sample_ratio must be between 0.0 and 1.0");
        }
        if self.timeout_secs == Some(0) {
            bail!("telemetry.timeout_secs must be > 0");
        }
        if self.max_queue_size == Some(0) || self.max_export_batch_size == Some(0) {
            bail!("telemetry.max_queue_size and telemetry.max_export_batch_size must be > 0");
        }
        if let (Some(queue), Some(batch)) = (self.max_queue_size, self.max_export_batch_size)
            && batch > queue
        {
            bail!("telemetry.max_export_batch_size must not exceed telemetry.max_queue_size");
        }
        if self.headers.len() > 64 || self.resource_attributes.len() > 128 {
            bail!("telemetry: at most 64 headers and 128 resource attributes");
        }
        if self.enabled && self.endpoint.is_some() {
            // Only an explicit endpoint can be checked without the
            // environment; the rest is checked when the exporter starts.
            storage_telemetry::resolve_target(&self.settings("", ""), |_| None)?;
        }
        Ok(())
    }

    /// Exporter settings for this node.
    pub fn settings(&self, node_id: &str, version: &str) -> storage_telemetry::Settings {
        storage_telemetry::Settings {
            endpoint: self.endpoint.clone().filter(|e| !e.trim().is_empty()),
            protocol: self.protocol().ok().flatten(),
            headers: self
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.expose().to_owned()))
                .collect(),
            timeout: self.timeout_secs.map(Duration::from_secs),
            ca_file: self.ca_file.clone(),
            service_name: self.service_name.clone(),
            service_version: (!version.is_empty()).then(|| version.to_owned()),
            service_instance_id: (!node_id.is_empty()).then(|| node_id.to_owned()),
            resource_attributes: self.resource_attributes.clone(),
            sample_ratio: self.sample_ratio,
            max_queue_size: self.max_queue_size,
            max_export_batch_size: self.max_export_batch_size,
            scheduled_delay: self.scheduled_delay_ms.map(Duration::from_millis),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_converts() {
        let mut config = TelemetryConfig::default();
        config.validate().unwrap();
        config.enabled = true;
        config.endpoint = Some("http://collector:4317".into());
        config.protocol = Some("grpc".into());
        config.sample_ratio = Some(0.25);
        config
            .headers
            .insert("authorization".into(), Secret::new("Bearer hunter2"));
        config.validate().unwrap();
        let settings = config.settings("node-7", "0.1.0");
        assert_eq!(settings.protocol, Some(storage_telemetry::Protocol::Grpc));
        assert_eq!(settings.service_instance_id.as_deref(), Some("node-7"));
        assert_eq!(settings.headers["authorization"], "Bearer hunter2");
        assert!(!format!("{config:?}").contains("hunter2"));
        assert!(!format!("{settings:?}").contains("hunter2"));

        for broken in [
            TelemetryConfig {
                protocol: Some("http/json".into()),
                ..TelemetryConfig::default()
            },
            TelemetryConfig {
                sample_ratio: Some(1.5),
                ..TelemetryConfig::default()
            },
            TelemetryConfig {
                enabled: true,
                endpoint: Some("collector:4317".into()),
                ..TelemetryConfig::default()
            },
            TelemetryConfig {
                max_queue_size: Some(10),
                max_export_batch_size: Some(100),
                ..TelemetryConfig::default()
            },
        ] {
            assert!(broken.validate().is_err(), "{broken:?}");
        }
    }
}
