//! # Jafari Storage Gateway
//!
//! Composes the HTTP surfaces of a node and serves them:
//!
//! * **data plane** ([`data_router`]) — S3 API and JTP endpoints, exposed to
//!   clients;
//! * **control plane** ([`admin_router`]) — admin API, health and Prometheus
//!   metrics, bound to a separate (by default loopback-only) listener so that
//!   administration is never reachable through the public data port;
//! * [`serve`] — a connection loop with connection limits, header-read
//!   timeouts (slow-loris protection), optional native TLS ([`tls`]) and
//!   graceful shutdown;
//! * request spans for OpenTelemetry tracing ([`RequestTracing`]).

mod admin;
mod console;
mod data;
mod metrics_exporter;
mod serve;
mod sts;
pub mod tls;
mod trace;

pub use admin::auth::{OidcLogin, Sessions};
pub use admin::users::PasswordLogin;
pub use admin::{AdminState, admin_router, audit_record_json, usage_json};
pub use data::{NodeInfo, data_router};
pub use metrics_exporter::{install_metrics, metrics_handle};
pub use serve::{ServeOptions, serve};
pub use tls::{MinTlsVersion, TlsSettings, TlsTerminator};
pub use trace::RequestTracing;
