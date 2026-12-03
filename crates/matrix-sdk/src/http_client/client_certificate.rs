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

//! TLS client certificates, to authenticate to a homeserver that requires
//! mutual TLS (mTLS).
//!
//! The HTTP client presenting the certificate is only used for the origins of
//! the homeserver (see [`ClientCertificateScope`]), every other request goes
//! through an HTTP client without it.

use std::{collections::HashSet, error::Error as StdError, fmt, sync::Arc};

use matrix_sdk_common::locks::RwLock;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::{
        ResolvesClientCert,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::CryptoProvider,
    pki_types::{
        CertificateDer, PrivateKeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime, alg_id,
        pem::{self, PemObject},
    },
    server::ParsedCertificate,
    sign::{CertifiedKey, Signer, SigningKey},
};
use rustls_platform_verifier::BuilderVerifierExt;
use tracing::{debug, warn};
use url::{Origin, Url};

use super::HttpSettings;
use crate::TlsCertificateError;

/// The maximum number of redirects followed by the HTTP client presenting the
/// client certificate, like the default policy of `reqwest`.
const MAX_REDIRECTS: usize = 10;

/// A TLS client certificate, to authenticate to a homeserver that requires
/// mutual TLS (mTLS).
///
/// The certificate is only presented to the origins of the homeserver: the
/// homeserver URL, the server name, the OAuth 2.0 authorization server and
/// the origins added with [`HttpSettings::client_certificate_origins`]. A
/// redirect to another origin is followed without the certificate.
///
/// The certificate is not compatible with
/// [`HttpSettings::additional_root_certificates`] and
/// [`HttpSettings::disable_built_in_root_certificates`]: the server's
/// certificate is verified by the platform, so a private certificate
/// authority must be trusted by the system.
#[derive(Clone)]
pub struct ClientCertificate {
    certified_key: Arc<CertifiedKey>,
}

impl ClientCertificate {
    /// Load a client certificate and its private key from PEM data.
    ///
    /// The data must contain the certificate chain, starting with the
    /// certificate of the client, and an unencrypted private key (PKCS#8,
    /// PKCS#1 or SEC1).
    pub fn from_pem(pem: &[u8]) -> Result<Self, ClientCertificateError> {
        let certificate_chain = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ClientCertificateError::InvalidPem(error.to_string()))?;
        if certificate_chain.is_empty() {
            return Err(ClientCertificateError::MissingCertificate);
        }

        let private_key = PrivateKeyDer::from_pem_slice(pem).map_err(|error| match error {
            pem::Error::NoItemsFound => ClientCertificateError::MissingPrivateKey,
            error => ClientCertificateError::InvalidPem(error.to_string()),
        })?;

        // Check that the certificate can be parsed, to report it separately
        // from errors about the private key.
        ParsedCertificate::try_from(&certificate_chain[0])
            .map_err(ClientCertificateError::InvalidCertificate)?;

        let certified_key =
            CertifiedKey::from_der(certificate_chain, private_key, crypto_provider()?.as_ref())
                .map_err(ClientCertificateError::InvalidPrivateKey)?;

        Ok(Self { certified_key: Arc::new(certified_key) })
    }

    /// Use a client certificate whose private key is kept outside of the
    /// SDK, for example in the iOS Keychain or the Android KeyChain.
    ///
    /// `certificate_chain` contains the DER-encoded certificates, starting
    /// with the certificate of the client. `signer` is asked to sign with
    /// the private key during each TLS handshake.
    pub fn with_signer(
        certificate_chain: Vec<Vec<u8>>,
        signer: Arc<dyn ClientCertificateSigner>,
    ) -> Result<Self, ClientCertificateError> {
        let certificate_chain =
            certificate_chain.into_iter().map(CertificateDer::from).collect::<Vec<_>>();
        let leaf = certificate_chain.first().ok_or(ClientCertificateError::MissingCertificate)?;
        let public_key = ParsedCertificate::try_from(leaf)
            .map_err(ClientCertificateError::InvalidCertificate)?
            .subject_public_key_info();
        let key_type = KeyType::from_spki(public_key.as_ref())
            .ok_or(ClientCertificateError::UnsupportedKeyType)?;

        let signing_key = ExternalSigningKey { key_type, public_key, signer };

        Ok(Self {
            certified_key: Arc::new(CertifiedKey::new(certificate_chain, Arc::new(signing_key))),
        })
    }

    /// The DER-encoded certificate of the client, the first certificate of
    /// the chain.
    pub fn certificate(&self) -> &[u8] {
        // The chain is never empty, the constructors check it.
        &self.certified_key.cert[0]
    }

    /// Build the TLS configuration presenting this certificate.
    ///
    /// It verifies the server's certificate with the platform verifier, like
    /// `reqwest` does by default.
    fn tls_config(
        &self,
        disable_ssl_verification: bool,
    ) -> Result<rustls::ClientConfig, ClientCertificateError> {
        let provider = crypto_provider()?;
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(ClientCertificateError::Tls)?;

        let builder = if disable_ssl_verification {
            warn!(
                "SSL verification disabled in the HTTP client presenting the client certificate!"
            );
            builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerifier(provider)))
        } else {
            builder.with_platform_verifier().map_err(ClientCertificateError::Tls)?
        };

        let mut config =
            builder.with_client_cert_resolver(Arc::new(ClientCertificateResolver(self.clone())));
        // The same protocols as `reqwest` with the `http2` feature.
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

        Ok(config)
    }
}

impl fmt::Debug for ClientCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCertificate")
            .field("chain_length", &self.certified_key.cert.len())
            .field("algorithm", &self.certified_key.key.algorithm())
            .finish_non_exhaustive()
    }
}

/// Signs with the private key of a [`ClientCertificate`] created with
/// [`ClientCertificate::with_signer()`].
pub trait ClientCertificateSigner: fmt::Debug + Send + Sync {
    /// Sign `message` with the private key, using `algorithm`.
    ///
    /// `message` is the full message to sign, not a digest. The algorithm is
    /// one of those that are compatible with the type of the key.
    ///
    /// This is called during the TLS handshake, on a thread of the async
    /// runtime, so it should not take long.
    fn sign(
        &self,
        algorithm: ClientCertificateSignatureAlgorithm,
        message: &[u8],
    ) -> Result<Vec<u8>, Box<dyn StdError + Send + Sync>>;
}

/// A signature algorithm used to prove the possession of the private key of a
/// [`ClientCertificate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientCertificateSignatureAlgorithm {
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    RsaPkcs1Sha256,
    /// RSASSA-PKCS1-v1_5 with SHA-384.
    RsaPkcs1Sha384,
    /// RSASSA-PKCS1-v1_5 with SHA-512.
    RsaPkcs1Sha512,
    /// RSASSA-PSS with SHA-256, MGF1 with SHA-256 and a 32 bytes salt.
    RsaPssSha256,
    /// RSASSA-PSS with SHA-384, MGF1 with SHA-384 and a 48 bytes salt.
    RsaPssSha384,
    /// RSASSA-PSS with SHA-512, MGF1 with SHA-512 and a 64 bytes salt.
    RsaPssSha512,
    /// ECDSA with the P-256 curve and SHA-256, DER-encoded like X9.62.
    EcdsaP256Sha256,
    /// ECDSA with the P-384 curve and SHA-384, DER-encoded like X9.62.
    EcdsaP384Sha384,
    /// ECDSA with the P-521 curve and SHA-512, DER-encoded like X9.62.
    EcdsaP521Sha512,
    /// Ed25519.
    Ed25519,
}

impl ClientCertificateSignatureAlgorithm {
    fn from_scheme(scheme: SignatureScheme) -> Option<Self> {
        Some(match scheme {
            SignatureScheme::RSA_PKCS1_SHA256 => Self::RsaPkcs1Sha256,
            SignatureScheme::RSA_PKCS1_SHA384 => Self::RsaPkcs1Sha384,
            SignatureScheme::RSA_PKCS1_SHA512 => Self::RsaPkcs1Sha512,
            SignatureScheme::RSA_PSS_SHA256 => Self::RsaPssSha256,
            SignatureScheme::RSA_PSS_SHA384 => Self::RsaPssSha384,
            SignatureScheme::RSA_PSS_SHA512 => Self::RsaPssSha512,
            SignatureScheme::ECDSA_NISTP256_SHA256 => Self::EcdsaP256Sha256,
            SignatureScheme::ECDSA_NISTP384_SHA384 => Self::EcdsaP384Sha384,
            SignatureScheme::ECDSA_NISTP521_SHA512 => Self::EcdsaP521Sha512,
            SignatureScheme::ED25519 => Self::Ed25519,
            _ => return None,
        })
    }
}

/// An error when creating or using a [`ClientCertificate`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientCertificateError {
    /// No certificate was found.
    #[error("no certificate was found")]
    MissingCertificate,

    /// No private key was found, or it is encrypted.
    #[error("no unencrypted private key was found")]
    MissingPrivateKey,

    /// The PEM data is invalid.
    #[error("invalid PEM data: {0}")]
    InvalidPem(String),

    /// The certificate of the client is invalid.
    #[error("invalid certificate: {0}")]
    InvalidCertificate(rustls::Error),

    /// The private key is invalid or doesn't match the certificate.
    #[error("invalid private key: {0}")]
    InvalidPrivateKey(rustls::Error),

    /// The type of the key of the certificate is not supported.
    #[error(
        "unsupported type of key, only RSA, ECDSA (P-256, P-384 and P-521) \
         and Ed25519 keys are supported"
    )]
    UnsupportedKeyType,

    /// The HTTP client is configured with custom root certificates, which
    /// can't be used together with a client certificate.
    #[error(
        "client certificates can't be used with additional root certificates \
         or without the built-in ones"
    )]
    UnsupportedRootCertificates,

    /// The HTTP client is a custom `reqwest::Client`, which can't present a
    /// client certificate.
    #[error("client certificates can't be used with a custom HTTP client")]
    CustomHttpClient,

    /// No `rustls` crypto provider is available, because none was installed
    /// as the default and the `rustls-aws-lc-rs` feature is disabled.
    #[error("no rustls crypto provider is available")]
    NoCryptoProvider,

    /// The TLS configuration couldn't be built.
    #[error("failed to configure TLS: {0}")]
    Tls(rustls::Error),

    /// The HTTP client couldn't be built.
    #[error("failed to build the HTTP client: {0}")]
    HttpClient(#[from] reqwest::Error),
}

/// The error returned to `rustls` when a [`ClientCertificateSigner`] fails,
/// to recognize it in [`TlsCertificateError::from_rustls_error()`].
#[derive(Debug, thiserror::Error)]
#[error("the client certificate's signer failed: {0}")]
struct ClientCertificateSigningError(Box<dyn StdError + Send + Sync>);

/// The crypto provider used by `reqwest`: the default one if it was
/// installed, otherwise aws-lc-rs.
fn crypto_provider() -> Result<Arc<CryptoProvider>, ClientCertificateError> {
    if let Some(provider) = CryptoProvider::get_default() {
        return Ok(provider.clone());
    }

    #[cfg(feature = "rustls-aws-lc-rs")]
    return Ok(Arc::new(rustls::crypto::aws_lc_rs::default_provider()));

    #[cfg(not(feature = "rustls-aws-lc-rs"))]
    Err(ClientCertificateError::NoCryptoProvider)
}

/// The type of key of a certificate, which determines the signature schemes
/// that can be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyType {
    Rsa,
    EcdsaP256,
    EcdsaP384,
    EcdsaP521,
    Ed25519,
}

impl KeyType {
    /// Get the type of key from a DER-encoded `SubjectPublicKeyInfo`.
    fn from_spki(spki: &[u8]) -> Option<Self> {
        // SubjectPublicKeyInfo ::= SEQUENCE {
        //     algorithm AlgorithmIdentifier,
        //     subjectPublicKey BIT STRING }
        let (SEQUENCE_TAG, spki, _) = read_der(spki)? else { return None };
        let (SEQUENCE_TAG, algorithm, _) = read_der(spki)? else { return None };

        // The `alg_id` constants contain the content of an
        // AlgorithmIdentifier: the algorithm and its parameters.
        if algorithm == alg_id::ECDSA_P256.as_ref() {
            Some(Self::EcdsaP256)
        } else if algorithm == alg_id::ECDSA_P384.as_ref() {
            Some(Self::EcdsaP384)
        } else if algorithm == alg_id::ECDSA_P521.as_ref() {
            Some(Self::EcdsaP521)
        } else if algorithm == alg_id::ED25519.as_ref() {
            Some(Self::Ed25519)
        } else {
            // The parameters of rsaEncryption must be NULL, but some encoders
            // omit them.
            let (OID_TAG, oid, _) = read_der(algorithm)? else { return None };
            let (OID_TAG, rsa_encryption, _) = read_der(alg_id::RSA_ENCRYPTION.as_ref())? else {
                return None;
            };
            (oid == rsa_encryption).then_some(Self::Rsa)
        }
    }

    /// The signature schemes that can be used with this type of key, by order
    /// of preference.
    ///
    /// SHA-256 is preferred because some key stores only allow a few digests.
    fn signature_schemes(self) -> &'static [SignatureScheme] {
        match self {
            Self::Rsa => &[
                SignatureScheme::RSA_PSS_SHA256,
                SignatureScheme::RSA_PSS_SHA384,
                SignatureScheme::RSA_PSS_SHA512,
                SignatureScheme::RSA_PKCS1_SHA256,
                SignatureScheme::RSA_PKCS1_SHA384,
                SignatureScheme::RSA_PKCS1_SHA512,
            ],
            Self::EcdsaP256 => &[SignatureScheme::ECDSA_NISTP256_SHA256],
            Self::EcdsaP384 => &[SignatureScheme::ECDSA_NISTP384_SHA384],
            Self::EcdsaP521 => &[SignatureScheme::ECDSA_NISTP521_SHA512],
            Self::Ed25519 => &[SignatureScheme::ED25519],
        }
    }

    fn algorithm(self) -> rustls::SignatureAlgorithm {
        match self {
            Self::Rsa => rustls::SignatureAlgorithm::RSA,
            Self::EcdsaP256 | Self::EcdsaP384 | Self::EcdsaP521 => {
                rustls::SignatureAlgorithm::ECDSA
            }
            Self::Ed25519 => rustls::SignatureAlgorithm::ED25519,
        }
    }
}

const SEQUENCE_TAG: u8 = 0x30;
const OID_TAG: u8 = 0x06;

/// Read a DER-encoded value, returning its tag, its content and the
/// remaining input.
fn read_der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, input) = input.split_first()?;
    let (&first_length_byte, input) = input.split_first()?;

    let (length, input) = if first_length_byte < 0x80 {
        (usize::from(first_length_byte), input)
    } else {
        let length_bytes_count = usize::from(first_length_byte & 0x7f);
        if length_bytes_count == 0 || length_bytes_count > 4 || input.len() < length_bytes_count {
            return None;
        }
        let (length_bytes, input) = input.split_at(length_bytes_count);
        let length =
            length_bytes.iter().fold(0usize, |length, &byte| (length << 8) | usize::from(byte));
        (length, input)
    };

    (input.len() >= length).then(|| (tag, &input[..length], &input[length..]))
}

/// A private key that is used through a [`ClientCertificateSigner`].
#[derive(Debug)]
struct ExternalSigningKey {
    key_type: KeyType,
    public_key: SubjectPublicKeyInfoDer<'static>,
    signer: Arc<dyn ClientCertificateSigner>,
}

impl SigningKey for ExternalSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        let scheme =
            self.key_type.signature_schemes().iter().copied().find(|s| offered.contains(s));

        if scheme.is_none() {
            warn!(
                ?offered,
                key_type = ?self.key_type,
                "The server doesn't support any signature scheme compatible with the client \
                 certificate"
            );
        }

        Some(Box::new(ExternalSigner { scheme: scheme?, signer: self.signer.clone() }))
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(self.public_key.clone())
    }

    fn algorithm(&self) -> rustls::SignatureAlgorithm {
        self.key_type.algorithm()
    }
}

#[derive(Debug)]
struct ExternalSigner {
    scheme: SignatureScheme,
    signer: Arc<dyn ClientCertificateSigner>,
}

impl Signer for ExternalSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        let algorithm = ClientCertificateSignatureAlgorithm::from_scheme(self.scheme)
            .expect("the scheme is one of those supported by the key type");

        self.signer.sign(algorithm, message).map_err(|error| {
            warn!("Failed to sign with the private key of the client certificate: {error}");
            rustls::Error::Other(rustls::OtherError(Arc::new(ClientCertificateSigningError(error))))
        })
    }

    fn scheme(&self) -> SignatureScheme {
        self.scheme
    }
}

/// Presents the client certificate whenever the server asks for one.
///
/// The server name is not known here, so the HTTP client using this resolver
/// must only be used for the origins of the [`ClientCertificateScope`].
#[derive(Debug)]
struct ClientCertificateResolver(ClientCertificate);

impl ResolvesClientCert for ClientCertificateResolver {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        debug!("Presenting the client certificate");
        Some(self.0.certified_key.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Accepts any server certificate, used when SSL verification is disabled.
#[derive(Debug)]
struct NoVerifier(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The origins to which the client certificate may be presented.
///
/// Only `https` origins are kept. An origin is only added when it is the
/// homeserver, or when it was announced by an origin that is already in the
/// scope, so a client certificate is never presented to an unrelated server.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClientCertificateScope(Arc<RwLock<HashSet<Origin>>>);

impl ClientCertificateScope {
    /// Allow presenting the client certificate to the origin of `url`.
    pub(crate) fn allow(&self, url: &Url) {
        if url.scheme() != "https" {
            return;
        }

        let origin = url.origin();
        let serialized_origin = origin.ascii_serialization();
        if self.0.write().insert(origin) {
            debug!(origin = serialized_origin, "Added an origin to the client certificate's scope");
        }
    }

    /// Whether the client certificate may be presented to the origin of
    /// `url`.
    pub(crate) fn allows(&self, url: &Url) -> bool {
        url.scheme() == "https" && self.0.read().contains(&url.origin())
    }

    /// A redirect policy that only follows redirects within the scope, and
    /// returns the redirect response otherwise.
    fn redirect_policy(&self) -> reqwest::redirect::Policy {
        let scope = self.clone();

        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if scope.allows(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        })
    }
}

/// Holds the HTTP client presenting the client certificate, and the scope in
/// which it may be used.
#[derive(Debug)]
pub(crate) struct ClientCertificateRouter {
    /// The settings to build the HTTP client presenting a client certificate.
    ///
    /// `None` for a custom `reqwest::Client`, which can't present one.
    settings: Option<HttpSettings>,
    scope: ClientCertificateScope,
    /// The HTTP client presenting the client certificate, if there is one.
    client: RwLock<Option<reqwest::Client>>,
}

impl ClientCertificateRouter {
    /// A router for a custom `reqwest::Client`, which never presents a client
    /// certificate.
    pub(crate) fn without_settings() -> Self {
        Self { settings: None, scope: Default::default(), client: Default::default() }
    }

    pub(crate) fn new(settings: HttpSettings) -> Result<Self, ClientCertificateError> {
        let scope = ClientCertificateScope::default();
        for url in &settings.client_certificate_origins {
            scope.allow(url);
        }

        let client = settings
            .client_certificate
            .as_ref()
            .map(|certificate| settings.make_client_with_certificate(certificate, &scope))
            .transpose()?;

        Ok(Self { settings: Some(settings), scope, client: RwLock::new(client) })
    }

    pub(crate) fn scope(&self) -> &ClientCertificateScope {
        &self.scope
    }

    /// The HTTP client presenting the client certificate, if there is one
    /// and it may be presented to `url`.
    pub(crate) fn client_for(&self, url: &Url) -> Option<reqwest::Client> {
        if !self.scope.allows(url) {
            return None;
        }

        self.client.read().clone()
    }

    /// Replace or remove the client certificate.
    ///
    /// New requests use a new HTTP client, so no connection or TLS session
    /// established with the previous certificate is reused.
    pub(crate) fn set_certificate(
        &self,
        certificate: Option<&ClientCertificate>,
    ) -> Result<(), ClientCertificateError> {
        let client = match certificate {
            Some(certificate) => {
                let settings =
                    self.settings.as_ref().ok_or(ClientCertificateError::CustomHttpClient)?;
                Some(settings.make_client_with_certificate(certificate, &self.scope)?)
            }
            None => None,
        };

        *self.client.write() = client;
        Ok(())
    }
}

impl HttpSettings {
    /// Build an HTTP client presenting `certificate`, for the origins of
    /// `scope`.
    pub(crate) fn make_client_with_certificate(
        &self,
        certificate: &ClientCertificate,
        scope: &ClientCertificateScope,
    ) -> Result<reqwest::Client, ClientCertificateError> {
        if self.disable_built_in_root_certificates || !self.additional_root_certificates.is_empty()
        {
            return Err(ClientCertificateError::UnsupportedRootCertificates);
        }

        let tls_config = certificate.tls_config(self.disable_ssl_verification)?;

        Ok(self
            .client_builder()?
            .tls_backend_preconfigured(tls_config)
            .redirect(scope.redirect_policy())
            .build()?)
    }
}

impl TlsCertificateError {
    /// Get the certificate error from a `rustls` error.
    pub(crate) fn from_rustls_error(error: &rustls::Error) -> Option<Self> {
        use rustls::AlertDescription;

        match error {
            rustls::Error::AlertReceived(AlertDescription::CertificateRequired) => {
                Some(Self::ClientCertificateRequired)
            }
            // The alerts a server sends when it doesn't accept the client
            // certificate. Some servers send them also when no certificate
            // was presented.
            rustls::Error::AlertReceived(
                AlertDescription::BadCertificate
                | AlertDescription::UnsupportedCertificate
                | AlertDescription::CertificateRevoked
                | AlertDescription::CertificateExpired
                | AlertDescription::CertificateUnknown
                | AlertDescription::UnknownCA
                | AlertDescription::AccessDenied,
            ) => Some(Self::ClientCertificateRejected),
            rustls::Error::InvalidCertificate(_) => Some(Self::ServerCertificateUntrusted),
            rustls::Error::Other(other)
                if other.0.downcast_ref::<ClientCertificateSigningError>().is_some() =>
            {
                Some(Self::ClientCertificateUnavailable)
            }
            _ => None,
        }
    }

    /// Find a certificate error in the chain of sources of `error`.
    pub(crate) fn from_error_chain(error: &(dyn StdError + 'static)) -> Option<Self> {
        let mut current = Some(error);

        while let Some(error) = current {
            if let Some(error) = error.downcast_ref::<rustls::Error>() {
                return Self::from_rustls_error(error);
            }

            // `io::Error::source()` skips the wrapped error, so it must be
            // inspected separately.
            if let Some(inner) =
                error.downcast_ref::<std::io::Error>().and_then(|error| error.get_ref())
                && let Some(certificate_error) = Self::from_error_chain(inner)
            {
                return Some(certificate_error);
            }

            current = error.source();
        }

        None
    }
}

#[cfg(test)]
mod tests;
