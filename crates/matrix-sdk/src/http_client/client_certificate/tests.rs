// Copyright 2026 The Matrix.org Foundation C.I.C.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Tests of client certificates against real TLS servers.

use std::{
    error::Error as StdError,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use assert_matches::assert_matches;
use bytes::Bytes;
use matrix_sdk_base::{SessionMeta, store::RoomLoadSettings};
use matrix_sdk_test::async_test;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, PublicKeyData,
};
use ruma::{
    api::{MatrixVersion, client::discovery::get_supported_versions},
    owned_device_id, owned_user_id,
};
use rustls::{
    RootCertStore, ServerConfig, SignatureScheme, SupportedProtocolVersion,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
    sign::SigningKey,
};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use url::Url;

use super::{
    ClientCertificate, ClientCertificateError, ClientCertificateSignatureAlgorithm,
    ClientCertificateSigner, KeyType,
};
use crate::{
    Client, ClientBuildError, HttpError, HttpSettings, RefreshTokenError, SessionTokens,
    TlsCertificateError,
    authentication::matrix::MatrixSession,
    config::RequestConfig,
    http_client::HttpClient,
    test_utils::client::{mock_session_tokens_with_refresh, oauth},
};

/// A certificate authority issuing certificates for the tests.
struct TestCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
}

impl TestCa {
    fn new(name: &str) -> Self {
        // Like `reqwest`, client certificates need a default crypto provider
        // when the `rustls-aws-lc-rs` feature is disabled, which is the
        // case in some feature sets tested by the CI.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let issuer = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        Self { issuer }
    }

    fn certificate(&self) -> CertificateDer<'static> {
        self.issuer.der().clone()
    }

    fn roots(&self) -> Arc<RootCertStore> {
        let mut roots = RootCertStore::empty();
        roots.add(self.certificate()).unwrap();
        Arc::new(roots)
    }

    /// Issue a certificate for a server, valid for `127.0.0.1`.
    fn issue_server_certificate(&self) -> IssuedCertificate {
        let mut params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        self.issue(params, &rcgen::PKCS_ECDSA_P256_SHA256)
    }

    /// Issue a certificate for a client, with a key of the given algorithm.
    fn issue_client_certificate(
        &self,
        algorithm: &'static rcgen::SignatureAlgorithm,
    ) -> IssuedCertificate {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name.push(DnType::CommonName, "client");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        self.issue(params, algorithm)
    }

    fn issue(
        &self,
        params: CertificateParams,
        algorithm: &'static rcgen::SignatureAlgorithm,
    ) -> IssuedCertificate {
        let key = KeyPair::generate_for(algorithm).unwrap();
        let certificate = params.signed_by(&key, &self.issuer).unwrap();
        IssuedCertificate {
            certificate: certificate.der().clone(),
            certificate_pem: certificate.pem(),
            key,
        }
    }
}

struct IssuedCertificate {
    certificate: CertificateDer<'static>,
    certificate_pem: String,
    key: KeyPair,
}

impl IssuedCertificate {
    /// The certificate and its private key, in PEM.
    fn pem(&self) -> String {
        format!("{}{}", self.certificate_pem, self.key.serialize_pem())
    }

    fn client_certificate(&self) -> ClientCertificate {
        ClientCertificate::from_pem(self.pem().as_bytes()).unwrap()
    }

    fn private_key(&self) -> Arc<dyn SigningKey> {
        rustls::crypto::aws_lc_rs::default_provider()
            .key_provider
            .load_private_key(PrivatePkcs8KeyDer::from(self.key.serialize_der()).into())
            .unwrap()
    }
}

/// Whether and how a [`TestServer`] asks for a client certificate.
enum ClientAuth<'a> {
    /// It doesn't ask for a client certificate.
    None,
    /// It asks for a client certificate issued by the CA, but accepts
    /// connections without one.
    Optional(&'a TestCa),
    /// It requires a client certificate issued by the CA.
    Required(&'a TestCa),
}

/// A request received by a [`TestServer`].
#[derive(Clone, Debug)]
struct ReceivedRequest {
    path: String,
    headers: Vec<(String, String)>,
}

impl ReceivedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str())
    }
}

struct TestResponse {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl TestResponse {
    fn json(value: serde_json::Value) -> Self {
        Self::text(200, "application/json", &value.to_string())
    }

    fn text(status: u16, content_type: &str, body: &str) -> Self {
        Self { status, headers: vec![("content-type", content_type.to_owned())], body: body.into() }
    }

    fn redirect(location: &str) -> Self {
        Self { status: 302, headers: vec![("location", location.to_owned())], body: Vec::new() }
    }

    fn not_found() -> Self {
        Self::text(
            404,
            "application/json",
            r#"{"errcode":"M_UNRECOGNIZED","error":"Unrecognized"}"#,
        )
    }
}

type Handler = Arc<dyn Fn(&ReceivedRequest) -> TestResponse + Send + Sync>;

/// A minimal HTTPS server, recording the client certificates presented to it.
struct TestServer {
    url: Url,
    /// The number of TCP connections.
    connections: Arc<AtomicUsize>,
    /// The client certificate of each connection with a successful handshake.
    client_certificates: Arc<Mutex<Vec<Option<CertificateDer<'static>>>>>,
    requests: Arc<Mutex<Vec<ReceivedRequest>>>,
    task: JoinHandle<()>,
}

impl TestServer {
    async fn start(
        server_ca: &TestCa,
        client_auth: ClientAuth<'_>,
        versions: &[&'static SupportedProtocolVersion],
        handler: impl Fn(&ReceivedRequest) -> TestResponse + Send + Sync + 'static,
    ) -> Self {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let builder = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .unwrap();
        let builder = match client_auth {
            ClientAuth::None => builder.with_no_client_auth(),
            ClientAuth::Optional(ca) => builder.with_client_cert_verifier(
                WebPkiClientVerifier::builder_with_provider(ca.roots(), provider)
                    .allow_unauthenticated()
                    .build()
                    .unwrap(),
            ),
            ClientAuth::Required(ca) => builder.with_client_cert_verifier(
                WebPkiClientVerifier::builder_with_provider(ca.roots(), provider).build().unwrap(),
            ),
        };
        let server_certificate = server_ca.issue_server_certificate();
        let mut config = builder
            .with_single_cert(
                vec![server_certificate.certificate],
                PrivatePkcs8KeyDer::from(server_certificate.key.serialize_der()).into(),
            )
            .unwrap();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url =
            Url::parse(&format!("https://127.0.0.1:{}", listener.local_addr().unwrap().port()))
                .unwrap();

        let acceptor = TlsAcceptor::from(Arc::new(config));
        let handler: Handler = Arc::new(handler);
        let connections = Arc::new(AtomicUsize::new(0));
        let client_certificates = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));

        let task = tokio::spawn({
            let connections = connections.clone();
            let client_certificates = client_certificates.clone();
            let requests = requests.clone();

            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    connections.fetch_add(1, Ordering::SeqCst);
                    let acceptor = acceptor.clone();
                    let handler = handler.clone();
                    let client_certificates = client_certificates.clone();
                    let requests = requests.clone();

                    tokio::spawn(async move {
                        // The handshake fails when a required certificate is
                        // missing or rejected.
                        let Ok(stream) = acceptor.accept(stream).await else { return };

                        let certificate = stream
                            .get_ref()
                            .1
                            .peer_certificates()
                            .and_then(|certificates| certificates.first().cloned());
                        client_certificates.lock().unwrap().push(certificate);

                        serve_connection(stream, &handler, &requests).await;
                    });
                }
            }
        });

        Self { url, connections, client_certificates, requests, task }
    }

    fn url(&self, path: &str) -> String {
        self.url.join(path).unwrap().to_string()
    }

    fn client_certificates(&self) -> Vec<Option<CertificateDer<'static>>> {
        self.client_certificates.lock().unwrap().clone()
    }

    fn requests(&self) -> Vec<ReceivedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve HTTP/1.1 requests on a connection until it is closed.
async fn serve_connection(
    stream: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    handler: &Handler,
    requests: &Mutex<Vec<ReceivedRequest>>,
) {
    let mut stream = BufReader::new(stream);

    loop {
        let mut request_line = String::new();
        if stream.read_line(&mut request_line).await.unwrap_or(0) == 0 {
            return;
        }
        let path = request_line.split_whitespace().nth(1).unwrap_or_default().to_owned();

        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_lowercase(), value.trim().to_owned()));
            }
        }

        let request = ReceivedRequest { path, headers };
        let content_length =
            request.header("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);
        let mut body = vec![0; content_length];
        if stream.read_exact(&mut body).await.is_err() {
            return;
        }

        let response = handler(&request);
        requests.lock().unwrap().push(request);

        let mut head = format!(
            "HTTP/1.1 {} Test\r\ncontent-length: {}\r\n",
            response.status,
            response.body.len()
        );
        for (name, value) in &response.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");

        let stream = stream.get_mut();
        if stream.write_all(head.as_bytes()).await.is_err()
            || stream.write_all(&response.body).await.is_err()
            || stream.flush().await.is_err()
        {
            return;
        }
    }
}

fn versions_response(_: &ReceivedRequest) -> TestResponse {
    TestResponse::json(json!({ "versions": ["v1.1"] }))
}

/// The response of a homeserver delegating authentication to `auth_url`.
fn auth_metadata_response(request: &ReceivedRequest, auth_url: &Url) -> TestResponse {
    if !request.path.ends_with("/auth_metadata") {
        return TestResponse::not_found();
    }

    TestResponse::json(json!({
        "issuer": auth_url,
        "authorization_endpoint": auth_url.join("/authorize").unwrap(),
        "token_endpoint": auth_url.join("/token").unwrap(),
        "registration_endpoint": auth_url.join("/register").unwrap(),
        "revocation_endpoint": auth_url.join("/revoke").unwrap(),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query", "fragment"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
    }))
}

/// The error page of nginx when `ssl_verify_client` is enabled.
fn nginx_error_page(message: &str) -> String {
    format!(
        "<html>\r\n<head><title>400 {message}</title></head>\r\n<body>\r\n\
         <center><h1>400 Bad Request</h1></center>\r\n<center>{message}</center>\r\n\
         <hr><center>nginx</center>\r\n</body>\r\n</html>\r\n"
    )
}

const TLS13: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13];
const TLS12: &[&SupportedProtocolVersion] = &[&rustls::version::TLS12];

/// A client for `homeserver`, without SSL verification since the test CA
/// isn't trusted by the platform verifier.
async fn client(homeserver: &TestServer, certificate: Option<ClientCertificate>) -> Client {
    let mut builder = Client::builder()
        .homeserver_url(&homeserver.url)
        .server_versions([MatrixVersion::V1_1])
        .request_config(RequestConfig::new().disable_retry())
        .disable_ssl_verification();
    if let Some(certificate) = certificate {
        builder = builder.client_certificate(certificate);
    }
    builder.build().await.unwrap()
}

async fn get(client: &Client, url: &str) -> Result<Vec<u8>, HttpError> {
    client.http_client().send_raw(http::Request::get(url).body(Bytes::new()).unwrap(), None).await
}

/// Signs with a software key, like a platform key store would.
#[derive(Debug)]
struct TestSigner {
    key: Arc<dyn SigningKey>,
    algorithms: Mutex<Vec<ClientCertificateSignatureAlgorithm>>,
    fail: bool,
}

impl TestSigner {
    fn new(certificate: &IssuedCertificate, fail: bool) -> Arc<Self> {
        Arc::new(Self { key: certificate.private_key(), algorithms: Default::default(), fail })
    }
}

impl ClientCertificateSigner for TestSigner {
    fn sign(
        &self,
        algorithm: ClientCertificateSignatureAlgorithm,
        message: &[u8],
    ) -> Result<Vec<u8>, Box<dyn StdError + Send + Sync>> {
        self.algorithms.lock().unwrap().push(algorithm);
        if self.fail {
            return Err("the key was removed".into());
        }

        let scheme = match algorithm {
            ClientCertificateSignatureAlgorithm::RsaPkcs1Sha256 => {
                SignatureScheme::RSA_PKCS1_SHA256
            }
            ClientCertificateSignatureAlgorithm::RsaPkcs1Sha384 => {
                SignatureScheme::RSA_PKCS1_SHA384
            }
            ClientCertificateSignatureAlgorithm::RsaPkcs1Sha512 => {
                SignatureScheme::RSA_PKCS1_SHA512
            }
            ClientCertificateSignatureAlgorithm::RsaPssSha256 => SignatureScheme::RSA_PSS_SHA256,
            ClientCertificateSignatureAlgorithm::RsaPssSha384 => SignatureScheme::RSA_PSS_SHA384,
            ClientCertificateSignatureAlgorithm::RsaPssSha512 => SignatureScheme::RSA_PSS_SHA512,
            ClientCertificateSignatureAlgorithm::EcdsaP256Sha256 => {
                SignatureScheme::ECDSA_NISTP256_SHA256
            }
            ClientCertificateSignatureAlgorithm::EcdsaP384Sha384 => {
                SignatureScheme::ECDSA_NISTP384_SHA384
            }
            ClientCertificateSignatureAlgorithm::EcdsaP521Sha512 => {
                SignatureScheme::ECDSA_NISTP521_SHA512
            }
            ClientCertificateSignatureAlgorithm::Ed25519 => SignatureScheme::ED25519,
        };
        let signer = self.key.choose_scheme(&[scheme]).ok_or("unsupported scheme")?;
        Ok(signer.sign(message)?)
    }
}

#[async_test]
async fn test_presents_certificate_to_homeserver() {
    for versions in [TLS13, TLS12] {
        let ca = TestCa::new("CA");
        let homeserver =
            TestServer::start(&ca, ClientAuth::Required(&ca), versions, versions_response).await;
        let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

        let client = client(&homeserver, Some(certificate.client_certificate())).await;
        client.send(get_supported_versions::Request::new()).await.unwrap();

        assert_eq!(homeserver.client_certificates(), [Some(certificate.certificate)]);
    }
}

#[async_test]
async fn test_does_not_present_certificate_outside_scope() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, versions_response).await;
    let other_server = TestServer::start(&ca, ClientAuth::Optional(&ca), TLS13, |_| {
        TestResponse::text(200, "text/plain", "other")
    })
    .await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    let client = client(&homeserver, Some(certificate.client_certificate())).await;
    assert_eq!(get(&client, &other_server.url("/file")).await.unwrap(), b"other");
    get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap();

    assert_eq!(other_server.client_certificates(), [None]);
    assert_eq!(homeserver.client_certificates(), [Some(certificate.certificate)]);
}

#[async_test]
async fn test_follows_redirect_outside_scope_without_certificate() {
    let ca = TestCa::new("CA");
    let cdn = TestServer::start(&ca, ClientAuth::Optional(&ca), TLS13, |_| {
        TestResponse::text(200, "application/octet-stream", "media")
    })
    .await;
    let cdn_url = cdn.url("/media");
    let homeserver = TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, move |request| {
        match request.path.as_str() {
            "/redirect" => TestResponse::redirect("/redirect-in-scope"),
            "/redirect-in-scope" => TestResponse::redirect(&cdn_url),
            _ => TestResponse::not_found(),
        }
    })
    .await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    let client = client(&homeserver, Some(certificate.client_certificate())).await;
    let request = http::Request::get(homeserver.url("/redirect"))
        .header(http::header::AUTHORIZATION, "Bearer secret")
        .header("x-custom", "kept")
        .body(Bytes::new())
        .unwrap();
    let body = client.http_client().send_raw(request, None).await.unwrap();

    assert_eq!(body, b"media");
    let homeserver_requests = homeserver.requests();
    let homeserver_paths = homeserver_requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>();
    assert_eq!(homeserver_paths, ["/redirect", "/redirect-in-scope"]);
    assert_eq!(homeserver_requests[1].header("authorization"), Some("Bearer secret"));
    assert_eq!(homeserver.client_certificates(), [Some(certificate.certificate)]);

    assert_eq!(cdn.client_certificates(), [None]);
    let cdn_requests = cdn.requests();
    assert_eq!(cdn_requests.len(), 1);
    assert_eq!(cdn_requests[0].header("authorization"), None);
    assert_eq!(cdn_requests[0].header("x-custom"), Some("kept"));
}

#[async_test]
async fn test_scope_includes_discovered_homeserver() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, versions_response).await;
    let homeserver_url = homeserver.url.to_string();
    let server = TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, move |request| {
        match request.path.as_str() {
            "/.well-known/matrix/client" => {
                TestResponse::json(json!({ "m.homeserver": { "base_url": homeserver_url } }))
            }
            _ => TestResponse::not_found(),
        }
    })
    .await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    let client = Client::builder()
        .server_name_or_homeserver_url(server.url.as_str())
        .server_versions([MatrixVersion::V1_1])
        .disable_ssl_verification()
        .client_certificate(certificate.client_certificate())
        .build()
        .await
        .unwrap();
    client.send(get_supported_versions::Request::new()).await.unwrap();

    assert_eq!(client.homeserver(), homeserver.url);
    assert_eq!(server.client_certificates(), [Some(certificate.certificate.clone())]);
    assert_eq!(homeserver.client_certificates(), [Some(certificate.certificate)]);
}

#[async_test]
async fn test_scope_includes_oauth_server_and_user_server_name() {
    let ca = TestCa::new("CA");
    let auth_server =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, |_| TestResponse::not_found())
            .await;
    let auth_url = auth_server.url.clone();
    let homeserver = TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, move |request| {
        auth_metadata_response(request, &auth_url)
    })
    .await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    let client = client(&homeserver, Some(certificate.client_certificate())).await;
    let http_client = client.http_client();

    assert!(!http_client.client_certificate_scope_allows(&auth_server.url));
    client.oauth().server_metadata().await.unwrap();
    assert!(http_client.client_certificate_scope_allows(&auth_server.url));
    // Only the origin matters.
    assert!(http_client.client_certificate_scope_allows(&auth_server.url.join("/other").unwrap()));

    let user_server_name = Url::parse("https://example.org").unwrap();
    assert!(!http_client.client_certificate_scope_allows(&user_server_name));
    let session = MatrixSession {
        meta: SessionMeta {
            user_id: owned_user_id!("@alice:example.org"),
            device_id: owned_device_id!("DEVICE"),
        },
        tokens: SessionTokens { access_token: "token".to_owned(), refresh_token: None },
    };
    client.matrix_auth().restore_session(session, RoomLoadSettings::default()).await.unwrap();
    assert!(http_client.client_certificate_scope_allows(&user_server_name));

    // Only HTTPS origins are allowed.
    let insecure_url = Url::parse("http://example.org").unwrap();
    assert!(!http_client.client_certificate_scope_allows(&insecure_url));
}

#[async_test]
async fn test_replace_and_remove_certificate() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, versions_response).await;
    let first = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    let second = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P384_SHA384);
    let versions_url = homeserver.url("/_matrix/client/versions");

    let client = client(&homeserver, Some(first.client_certificate())).await;
    get(&client, &versions_url).await.unwrap();

    client.set_client_certificate(Some(second.client_certificate())).unwrap();
    get(&client, &versions_url).await.unwrap();

    client.set_client_certificate(None).unwrap();
    let error = get(&client, &versions_url).await.unwrap_err();
    assert_eq!(error.tls_certificate_error(), Some(TlsCertificateError::ClientCertificateRequired));

    // The connection with the previous certificate isn't reused.
    assert_eq!(
        homeserver.client_certificates(),
        [Some(first.certificate), Some(second.certificate)]
    );
}

#[async_test]
async fn test_set_certificate_on_client_built_without_one() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, versions_response).await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    let client = client(&homeserver, None).await;
    client.set_client_certificate(Some(certificate.client_certificate())).unwrap();
    get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap();

    assert_eq!(homeserver.client_certificates(), [Some(certificate.certificate)]);
}

#[async_test]
async fn test_signer() {
    let cases = [
        (&rcgen::PKCS_RSA_SHA256, TLS13, ClientCertificateSignatureAlgorithm::RsaPssSha256),
        (&rcgen::PKCS_RSA_SHA256, TLS12, ClientCertificateSignatureAlgorithm::RsaPssSha256),
        (
            &rcgen::PKCS_ECDSA_P256_SHA256,
            TLS13,
            ClientCertificateSignatureAlgorithm::EcdsaP256Sha256,
        ),
        (
            &rcgen::PKCS_ECDSA_P256_SHA256,
            TLS12,
            ClientCertificateSignatureAlgorithm::EcdsaP256Sha256,
        ),
        (
            &rcgen::PKCS_ECDSA_P384_SHA384,
            TLS13,
            ClientCertificateSignatureAlgorithm::EcdsaP384Sha384,
        ),
        (&rcgen::PKCS_ED25519, TLS13, ClientCertificateSignatureAlgorithm::Ed25519),
    ];

    for (key_algorithm, versions, expected_algorithm) in cases {
        let ca = TestCa::new("CA");
        let homeserver =
            TestServer::start(&ca, ClientAuth::Required(&ca), versions, versions_response).await;
        let certificate = ca.issue_client_certificate(key_algorithm);
        let signer = TestSigner::new(&certificate, false);
        let client_certificate = ClientCertificate::with_signer(
            vec![certificate.certificate.to_vec(), ca.certificate().to_vec()],
            signer.clone(),
        )
        .unwrap();

        let client = client(&homeserver, Some(client_certificate)).await;
        get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap();

        assert_eq!(*signer.algorithms.lock().unwrap(), [expected_algorithm], "{key_algorithm:?}");
        assert_eq!(homeserver.client_certificates(), [Some(certificate.certificate)]);
    }
}

#[async_test]
async fn test_standalone_http_client_with_origins() {
    let ca = TestCa::new("CA");
    let server =
        TestServer::start(&ca, ClientAuth::Optional(&ca), TLS13, |_| TestResponse::json(json!({})))
            .await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    let request = || {
        http::Request::get(server.url("/.well-known/element/element.json"))
            .body(Bytes::new())
            .unwrap()
    };

    let mut settings = HttpSettings {
        disable_ssl_verification: true,
        client_certificate: Some(certificate.client_certificate()),
        ..Default::default()
    };

    let without_origin = HttpClient::with_settings(settings.clone(), RequestConfig::new()).unwrap();
    without_origin.send_raw(request(), None).await.unwrap();

    settings.client_certificate_origins = vec![server.url.clone()];
    let with_origin = HttpClient::with_settings(settings, RequestConfig::new()).unwrap();
    with_origin.send_raw(request(), None).await.unwrap();

    assert_eq!(server.client_certificates(), [None, Some(certificate.certificate)]);
}

#[async_test]
async fn test_error_client_certificate_required() {
    for versions in [TLS13, TLS12] {
        let ca = TestCa::new("CA");
        let homeserver =
            TestServer::start(&ca, ClientAuth::Required(&ca), versions, versions_response).await;

        let client = client(&homeserver, None).await;
        let error = get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap_err();

        assert_eq!(
            error.tls_certificate_error(),
            Some(TlsCertificateError::ClientCertificateRequired),
            "{error:?}"
        );
    }
}

#[async_test]
async fn test_error_client_certificate_rejected() {
    for versions in [TLS13, TLS12] {
        let ca = TestCa::new("CA");
        let other_ca = TestCa::new("Other CA");
        let homeserver =
            TestServer::start(&ca, ClientAuth::Required(&ca), versions, versions_response).await;
        let certificate = other_ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

        let client = client(&homeserver, Some(certificate.client_certificate())).await;
        let error = get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap_err();

        assert_eq!(
            error.tls_certificate_error(),
            Some(TlsCertificateError::ClientCertificateRejected),
            "{error:?}"
        );
    }
}

#[async_test]
async fn test_error_client_certificate_unavailable() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, versions_response).await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    let client_certificate = ClientCertificate::with_signer(
        vec![certificate.certificate.to_vec()],
        TestSigner::new(&certificate, true),
    )
    .unwrap();

    let client = client(&homeserver, Some(client_certificate)).await;
    let error = get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap_err();

    assert_eq!(
        error.tls_certificate_error(),
        Some(TlsCertificateError::ClientCertificateUnavailable),
        "{error:?}"
    );
}

#[async_test]
async fn test_error_server_certificate_untrusted() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Optional(&ca), TLS13, versions_response).await;
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    // The test CA is not trusted by the platform.
    let error = Client::builder()
        .server_name_or_homeserver_url(homeserver.url.as_str())
        .client_certificate(certificate.client_certificate())
        .build()
        .await
        .unwrap_err();

    assert_eq!(
        error.tls_certificate_error(),
        Some(TlsCertificateError::ServerCertificateUntrusted),
        "{error:?}"
    );
    // The certificate of the server is verified before the client certificate
    // is presented.
    assert!(homeserver.client_certificates().is_empty());
}

#[async_test]
async fn test_error_from_reverse_proxy_page() {
    let pages = [
        ("No required SSL certificate was sent", TlsCertificateError::ClientCertificateRequired),
        ("The SSL certificate error", TlsCertificateError::ClientCertificateRejected),
    ];

    for (message, expected_error) in pages {
        let ca = TestCa::new("CA");
        let page = nginx_error_page(message);
        let homeserver = TestServer::start(&ca, ClientAuth::None, TLS13, move |_| {
            TestResponse::text(400, "text/html", &page)
        })
        .await;

        // Both the well-known lookup and the check of the versions fail.
        let error = Client::builder()
            .server_name_or_homeserver_url(homeserver.url.as_str())
            .disable_ssl_verification()
            .build()
            .await
            .unwrap_err();
        assert_eq!(error.tls_certificate_error(), Some(expected_error), "{error:?}");

        let client = client(&homeserver, None).await;
        let error = client.send(get_supported_versions::Request::new()).await.unwrap_err();
        assert_eq!(error.tls_certificate_error(), Some(expected_error), "{error:?}");
    }
}

#[async_test]
async fn test_oauth_certificate_errors() {
    let ca = TestCa::new("CA");
    let other_ca = TestCa::new("Other CA");
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    // An authorization server that doesn't trust the certificate during the TLS
    // handshake, and one behind a reverse proxy that reports it.
    let rejecting_server = TestServer::start(&ca, ClientAuth::Required(&other_ca), TLS13, |_| {
        TestResponse::not_found()
    })
    .await;
    let page = nginx_error_page("The SSL certificate error");
    let proxied_server = TestServer::start(&ca, ClientAuth::None, TLS13, move |_| {
        TestResponse::text(400, "text/html", &page)
    })
    .await;

    for auth_server in [&rejecting_server, &proxied_server] {
        let auth_url = auth_server.url.clone();
        let homeserver = TestServer::start(&ca, ClientAuth::Required(&ca), TLS13, move |request| {
            auth_metadata_response(request, &auth_url)
        })
        .await;
        let client = client(&homeserver, Some(certificate.client_certificate())).await;
        let oauth = client.oauth();
        oauth
            .restore_session(
                oauth::mock_session(mock_session_tokens_with_refresh()),
                RoomLoadSettings::default(),
            )
            .await
            .unwrap();

        let error = oauth.refresh_access_token().await.unwrap_err();

        let oauth_error = assert_matches!(&error, RefreshTokenError::OAuth(error) => error);
        assert_eq!(
            oauth_error.tls_certificate_error(),
            Some(TlsCertificateError::ClientCertificateRejected),
            "{oauth_error:?}"
        );
        assert_eq!(
            HttpError::RefreshToken(error).tls_certificate_error(),
            Some(TlsCertificateError::ClientCertificateRejected)
        );
    }

    // The refresh request reached the reverse proxy.
    assert_eq!(proxied_server.requests().len(), 1);
}

#[async_test]
async fn test_certificate_errors_are_not_retried() {
    let ca = TestCa::new("CA");
    let homeserver =
        TestServer::start(&ca, ClientAuth::Required(&ca), TLS12, versions_response).await;

    let client = Client::builder()
        .homeserver_url(&homeserver.url)
        .server_versions([MatrixVersion::V1_1])
        .request_config(RequestConfig::new().retry_limit(3))
        .disable_ssl_verification()
        .build()
        .await
        .unwrap();
    get(&client, &homeserver.url("/_matrix/client/versions")).await.unwrap_err();

    assert_eq!(homeserver.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn test_from_pem_errors() {
    let ca = TestCa::new("CA");
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    let other = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    assert_matches!(
        ClientCertificate::from_pem(certificate.key.serialize_pem().as_bytes()),
        Err(ClientCertificateError::MissingCertificate)
    );
    assert_matches!(
        ClientCertificate::from_pem(certificate.certificate_pem.as_bytes()),
        Err(ClientCertificateError::MissingPrivateKey)
    );

    let mismatched = format!("{}{}", certificate.certificate_pem, other.key.serialize_pem());
    assert_matches!(
        ClientCertificate::from_pem(mismatched.as_bytes()),
        Err(ClientCertificateError::InvalidPrivateKey(_))
    );

    // `bm90IGEgY2VydGlmaWNhdGU=` is "not a certificate".
    let invalid_certificate = format!(
        "-----BEGIN CERTIFICATE-----\nbm90IGEgY2VydGlmaWNhdGU=\n-----END CERTIFICATE-----\n{}",
        certificate.key.serialize_pem()
    );
    assert_matches!(
        ClientCertificate::from_pem(invalid_certificate.as_bytes()),
        Err(ClientCertificateError::InvalidCertificate(_))
    );

    let client_certificate = certificate.client_certificate();
    assert_eq!(client_certificate.certificate(), certificate.certificate.as_ref());
}

#[test]
fn test_with_signer_errors() {
    let ca = TestCa::new("CA");
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);
    let signer = TestSigner::new(&certificate, false);

    assert_matches!(
        ClientCertificate::with_signer(Vec::new(), signer.clone()),
        Err(ClientCertificateError::MissingCertificate)
    );
    assert_matches!(
        ClientCertificate::with_signer(vec![b"not a certificate".to_vec()], signer),
        Err(ClientCertificateError::InvalidCertificate(_))
    );
}

#[async_test]
async fn test_unsupported_root_certificates() {
    let ca = TestCa::new("CA");
    let certificate = ca.issue_client_certificate(&rcgen::PKCS_ECDSA_P256_SHA256);

    let error = Client::builder()
        .homeserver_url("https://example.org")
        .add_root_certificates(vec![reqwest::Certificate::from_der(&ca.certificate()).unwrap()])
        .client_certificate(certificate.client_certificate())
        .build()
        .await
        .unwrap_err();

    assert_matches!(
        error,
        ClientBuildError::Http(HttpError::ClientCertificate(
            ClientCertificateError::UnsupportedRootCertificates
        ))
    );
}

#[test]
fn test_key_type_from_spki() {
    let key_types = [
        (&rcgen::PKCS_RSA_SHA256, KeyType::Rsa),
        (&rcgen::PKCS_ECDSA_P256_SHA256, KeyType::EcdsaP256),
        (&rcgen::PKCS_ECDSA_P384_SHA384, KeyType::EcdsaP384),
        (&rcgen::PKCS_ED25519, KeyType::Ed25519),
    ];

    for (algorithm, key_type) in key_types {
        let key = KeyPair::generate_for(algorithm).unwrap();
        assert_eq!(
            KeyType::from_spki(&key.subject_public_key_info()),
            Some(key_type),
            "{algorithm:?}"
        );
    }

    // rsaEncryption without its NULL parameters.
    let spki = [
        0x30, 0x10, 0x30, 0x0b, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01,
        0x03, 0x01, 0x00,
    ];
    assert_eq!(KeyType::from_spki(&spki), Some(KeyType::Rsa));

    assert_eq!(KeyType::from_spki(&[]), None);
    // Truncated.
    assert_eq!(KeyType::from_spki(&[0x30, 0x05, 0x30]), None);
    // An unknown algorithm.
    assert_eq!(KeyType::from_spki(&[0x30, 0x06, 0x30, 0x04, 0x06, 0x02, 0x2a, 0x03]), None);
}
