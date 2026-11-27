//! Native TLS (rustls, `ring` provider).
//!
//! Certificates are PEM files (full chain + private key). The files are
//! re-read when they change on disk (checked every `reload_interval`), so a
//! renewed Let's Encrypt certificate is picked up without a restart. A
//! broken renewal never takes the listener down: the previous certificate
//! stays in use and the error is logged.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use rustls::crypto::ring as provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ServerConfig, SupportedProtocolVersion};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

/// Lowest protocol version accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinTlsVersion {
    Tls12,
    Tls13,
}

impl MinTlsVersion {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "1.2" => Some(Self::Tls12),
            "1.3" => Some(Self::Tls13),
            _ => None,
        }
    }

    fn versions(self) -> &'static [&'static SupportedProtocolVersion] {
        static BOTH: [&SupportedProtocolVersion; 2] =
            [&rustls::version::TLS13, &rustls::version::TLS12];
        static ONLY_13: [&SupportedProtocolVersion; 1] = [&rustls::version::TLS13];
        match self {
            Self::Tls12 => &BOTH,
            Self::Tls13 => &ONLY_13,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TlsSettings {
    /// PEM certificate chain (leaf first).
    pub cert_file: PathBuf,
    /// PEM private key (PKCS#8, PKCS#1 or SEC1).
    pub key_file: PathBuf,
    pub min_version: MinTlsVersion,
    /// How often the files are checked for changes; zero disables reloads.
    pub reload_interval: Duration,
}

#[derive(Debug)]
pub struct TlsError(String);

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TlsError {}

fn load_key(settings: &TlsSettings) -> Result<Arc<CertifiedKey>, TlsError> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&settings.cert_file)
        .and_then(|certs| certs.collect())
        .map_err(|e| {
            TlsError(format!(
                "cannot read certificates from {}: {e}",
                settings.cert_file.display()
            ))
        })?;
    if chain.is_empty() {
        return Err(TlsError(format!(
            "{} contains no certificate",
            settings.cert_file.display()
        )));
    }
    let key = PrivateKeyDer::from_pem_file(&settings.key_file).map_err(|e| {
        TlsError(format!(
            "cannot read private key from {}: {e}",
            settings.key_file.display()
        ))
    })?;
    let certified = CertifiedKey::from_der(chain, key, &provider::default_provider())
        .map_err(|e| TlsError(format!("certificate and key do not match: {e}")))?;
    Ok(Arc::new(certified))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Serves the current certificate; swapped atomically on reload.
#[derive(Debug)]
struct ReloadingResolver {
    current: RwLock<Arc<CertifiedKey>>,
}

impl ResolvesServerCert for ReloadingResolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.read().expect("tls resolver poisoned").clone())
    }
}

/// A TLS acceptor whose certificate follows the files on disk.
#[derive(Clone)]
pub struct TlsTerminator {
    acceptor: TlsAcceptor,
    resolver: Arc<ReloadingResolver>,
    settings: Arc<TlsSettings>,
}

impl TlsTerminator {
    /// Load the certificate and build the server configuration. Fails on
    /// unreadable files or a key that does not match the certificate.
    pub fn new(settings: TlsSettings) -> Result<Self, TlsError> {
        let resolver = Arc::new(ReloadingResolver {
            current: RwLock::new(load_key(&settings)?),
        });
        let mut config =
            ServerConfig::builder_with_provider(Arc::new(provider::default_provider()))
                .with_protocol_versions(settings.min_version.versions())
                .map_err(|e| TlsError(format!("invalid TLS versions: {e}")))?
                .with_no_client_auth()
                .with_cert_resolver(resolver.clone());
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Self {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            resolver,
            settings: Arc::new(settings),
        })
    }

    pub fn acceptor(&self) -> &TlsAcceptor {
        &self.acceptor
    }

    /// Re-read the files now. On failure the previous certificate stays.
    pub fn reload(&self) -> Result<(), TlsError> {
        let key = load_key(&self.settings)?;
        *self
            .resolver
            .current
            .write()
            .expect("tls resolver poisoned") = key;
        Ok(())
    }

    /// Watch the files and reload when either changes, until `shutdown`.
    pub async fn watch(self, shutdown: CancellationToken) {
        let interval = self.settings.reload_interval;
        if interval.is_zero() {
            return;
        }
        let stamp = |s: &TlsSettings| (modified(&s.cert_file), modified(&s.key_file));
        let mut last = stamp(&self.settings);
        loop {
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = shutdown.cancelled() => return,
            }
            let now = stamp(&self.settings);
            if now == last {
                continue;
            }
            match self.reload() {
                Ok(()) => {
                    last = now;
                    tracing::info!(cert = %self.settings.cert_file.display(), "TLS certificate reloaded");
                    metrics::counter!("jafari_tls_reloads_total", "result" => "ok").increment(1);
                }
                // Files may be mid-rotation (key written before the chain):
                // keep serving the old pair and retry on the next tick.
                Err(err) => {
                    tracing::error!(error = %err, "TLS certificate reload failed; keeping the previous one");
                    metrics::counter!("jafari_tls_reloads_total", "result" => "error").increment(1);
                }
            }
        }
    }
}
