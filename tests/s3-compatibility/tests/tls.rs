//! Native TLS: AWS SDK over HTTPS, ALPN, protocol floor, certificate reload,
//! and `aws:SecureTransport` for policies.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_smithy_http_client::tls::{Provider, TlsContext, TrustStore};
use common::*;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsConnector;

struct Pair {
    cert_pem: String,
    key_pem: String,
}

fn self_signed() -> Pair {
    let generated =
        rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    Pair {
        cert_pem: generated.cert.pem(),
        key_pem: generated.signing_key.serialize_pem(),
    }
}

fn write_pair(dir: &Path, pair: &Pair) {
    std::fs::write(dir.join("cert.pem"), &pair.cert_pem).unwrap();
    std::fs::write(dir.join("key.pem"), &pair.key_pem).unwrap();
}

async fn tls_node(pair: &Pair, min_version: &str) -> (TestNode, tempfile::TempDir) {
    let certs = tempfile::tempdir().unwrap();
    write_pair(certs.path(), pair);
    let (cert, key) = (certs.path().join("cert.pem"), certs.path().join("key.pem"));
    let min_version = min_version.to_owned();
    let mut node = TestNode::start_with(tempfile::tempdir().unwrap(), move |config| {
        config.server.tls.enabled = true;
        config.server.tls.cert_file = cert;
        config.server.tls.key_file = key;
        config.server.tls.min_version = min_version;
        config.server.tls.reload_interval_secs = 1;
    })
    .await;
    node.endpoint = node.endpoint.replace("http://", "https://");
    (node, certs)
}

/// An AWS SDK client that trusts `ca_pem` (aws-lc on the client side,
/// ring on the server side).
fn sdk_client(endpoint: &str, ca_pem: &str) -> aws_sdk_s3::Client {
    let http = aws_smithy_http_client::Builder::new()
        .tls_provider(Provider::Rustls(CryptoMode::AwsLc))
        .tls_context(
            TlsContext::builder()
                .with_trust_store(TrustStore::empty().with_pem_certificate(ca_pem.as_bytes()))
                .build()
                .unwrap(),
        )
        .build_https();
    let base = client_for(endpoint, ACCESS_KEY, SECRET_KEY);
    aws_sdk_s3::Client::from_conf(base.config().to_builder().http_client(http).build())
}

fn connector(
    ca_pem: &str,
    versions: &[&'static rustls::SupportedProtocolVersion],
    alpn: &[&[u8]],
) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(versions)
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    TlsConnector::from(Arc::new(config))
}

fn addr(node: &TestNode) -> std::net::SocketAddr {
    node.handle.as_ref().unwrap().data_addr
}

/// Raw HTTP/1.1 GET over TLS; returns the response head and body.
async fn https_get(node: &TestNode, ca_pem: &str, path: &str) -> String {
    let tcp = tokio::net::TcpStream::connect(addr(node)).await.unwrap();
    let mut tls = connector(ca_pem, rustls::DEFAULT_VERSIONS, &[b"http/1.1"])
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    tls.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut response = String::new();
    tls.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn sdk_works_over_https() {
    let pair = self_signed();
    let (node, _certs) = tls_node(&pair, "1.2").await;
    let client = sdk_client(&node.endpoint, &pair.cert_pem);
    client
        .create_bucket()
        .bucket("secure")
        .send()
        .await
        .unwrap();
    let body = payload(300_000, 7);
    client
        .put_object()
        .bucket("secure")
        .key("blob")
        .body(ByteStream::from(body.clone()))
        .send()
        .await
        .unwrap();
    let read = client
        .get_object()
        .bucket("secure")
        .key("blob")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(read.as_ref(), body.as_slice());

    // Plain HTTP on the TLS port gets no HTTP answer.
    let mut tcp = tokio::net::TcpStream::connect(addr(&node)).await.unwrap();
    tcp.write_all(b"GET /jtp/v1/health HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), tcp.read_to_end(&mut buf)).await;
    assert!(!String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 200"));
}

#[tokio::test]
async fn alpn_and_protocol_floor() {
    let pair = self_signed();
    let (node, _certs) = tls_node(&pair, "1.3").await;
    let name = || ServerName::try_from("localhost").unwrap();

    let tcp = tokio::net::TcpStream::connect(addr(&node)).await.unwrap();
    let tls = connector(&pair.cert_pem, rustls::ALL_VERSIONS, &[b"h2", b"http/1.1"])
        .connect(name(), tcp)
        .await
        .unwrap();
    let (_, session) = tls.get_ref();
    assert_eq!(session.alpn_protocol(), Some(&b"h2"[..]));
    assert_eq!(
        session.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );

    // A TLS 1.2-only client is refused when the floor is 1.3.
    let tcp = tokio::net::TcpStream::connect(addr(&node)).await.unwrap();
    assert!(
        connector(&pair.cert_pem, &[&rustls::version::TLS12], &[])
            .connect(name(), tcp)
            .await
            .is_err()
    );
    assert!(
        https_get(&node, &pair.cert_pem, "/jtp/v1/health")
            .await
            .starts_with("HTTP/1.1 200")
    );
}

#[tokio::test]
async fn certificates_reload_and_bad_renewals_are_ignored() {
    let first = self_signed();
    let (node, certs) = tls_node(&first, "1.2").await;
    assert!(
        https_get(&node, &first.cert_pem, "/jtp/v1/health")
            .await
            .starts_with("HTTP/1.1 200")
    );

    // A half-written renewal (garbage key) keeps the old certificate.
    std::fs::write(certs.path().join("key.pem"), "not a key").unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        https_get(&node, &first.cert_pem, "/jtp/v1/health")
            .await
            .starts_with("HTTP/1.1 200")
    );

    // A complete renewal is picked up without a restart.
    let second = self_signed();
    write_pair(certs.path(), &second);
    let mut switched = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let tcp = tokio::net::TcpStream::connect(addr(&node)).await.unwrap();
        if connector(&second.cert_pem, rustls::DEFAULT_VERSIONS, &[])
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .is_ok()
        {
            switched = true;
            break;
        }
    }
    assert!(switched, "the renewed certificate is served");
}

#[tokio::test]
async fn invalid_tls_setup_fails_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_for(dir.path().to_path_buf());
    config.server.tls.enabled = true;
    config.server.tls.cert_file = dir.path().join("missing.pem");
    config.server.tls.key_file = dir.path().join("missing-key.pem");
    let err = storage_server::start(config)
        .await
        .err()
        .expect("must fail");
    assert!(format!("{err:#}").contains("TLS"), "{err:#}");

    let mut config = config_for(tempfile::tempdir().unwrap().path().to_path_buf());
    config.server.tls.enabled = true;
    config.server.tls.min_version = "1.1".into();
    assert!(config.validate().is_err());
}

#[tokio::test]
async fn secure_transport_condition_sees_native_tls() {
    let pair = self_signed();
    let (node, _certs) = tls_node(&pair, "1.2").await;
    let client = sdk_client(&node.endpoint, &pair.cert_pem);
    client
        .create_bucket()
        .bucket("tls-only")
        .send()
        .await
        .unwrap();
    client
        .put_object()
        .bucket("tls-only")
        .key("public.txt")
        .body(ByteStream::from_static(b"hello"))
        .send()
        .await
        .unwrap();
    client
        .put_bucket_policy()
        .bucket("tls-only")
        .policy(
            serde_json::json!({
                "Version": "2012-10-17",
                "Statement": [{
                    "Effect": "Allow",
                    "Principal": "*",
                    "Action": "s3:GetObject",
                    "Resource": "arn:aws:s3:::tls-only/*",
                    "Condition": { "Bool": { "aws:SecureTransport": "true" } }
                }]
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    let response = https_get(&node, &pair.cert_pem, "/tls-only/public.txt").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("hello"));
}
