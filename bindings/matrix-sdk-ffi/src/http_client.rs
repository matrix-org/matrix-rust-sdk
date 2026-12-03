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

use std::{fmt, sync::Arc};

use matrix_sdk::{HttpError, bytes::Bytes, reqwest::Certificate};
use matrix_sdk_base::http;
use matrix_sdk_common::{SendOutsideWasm, SyncOutsideWasm};
use ruma::api::error::ErrorBody;
use tracing::warn;
use uniffi::UnexpectedUniFFICallbackError;
use url::Url;

use crate::client_builder::RequestConfig;

/// A standalone HTTP client, configured with the same [`HttpSettings`] and
/// [`RequestConfig`] as the ones used by a `Client`, including its retry
/// behaviour, certificates, user-agent, etc.
#[derive(uniffi::Object)]
pub struct HttpClient {
    pub(crate) inner: matrix_sdk::HttpClient,
}

#[matrix_sdk_ffi_macros::export]
impl HttpClient {
    #[uniffi::constructor]
    pub fn from_settings(
        http_settings: HttpSettings,
        request_config: RequestConfig,
    ) -> Result<Self, HttpClientError> {
        let inner =
            matrix_sdk::HttpClient::with_settings(http_settings.into(), request_config.into())
                .map_err(|error| HttpClientError::HttpClientCreation {
                    error: error.to_string(),
                })?;
        Ok(Self { inner })
    }

    /// Send a `GET` request to `url` and return the raw bytes of the
    /// response.
    ///
    ///  Note: When an HTTP error occurs, the error response can be found in the
    ///  `HttpClientError::GetUrl`'s `details` field.
    pub async fn get_url(&self, url: String) -> Result<Vec<u8>, HttpClientError> {
        let request = http::Request::get(&url)
            .body(Bytes::new())
            .map_err(|error| HttpClientError::FailedToFormatUrl { url, msg: error.to_string() })?;
        self.inner.send_raw(request, None).await.map_err(HttpClientError::from_get_url_error)
    }
}

#[derive(uniffi::Record, Default, Clone)]
pub struct HttpSettings {
    #[uniffi(default = false)]
    pub disable_ssl_verification: bool,
    #[uniffi(default = None)]
    pub proxy: Option<String>,
    #[uniffi(default = None)]
    pub user_agent: Option<String>,
    #[uniffi(default = None)]
    pub additional_root_certificates: Option<Vec<Arc<HttpCertificate>>>,
    #[uniffi(default = false)]
    pub disable_built_in_root_certificates: bool,
    /// A TLS client certificate to present to the homeserver, if it requires
    /// mutual TLS (mTLS).
    ///
    /// For a client, it is only presented to the homeserver, its server name,
    /// its OAuth 2.0 server and `client_certificate_origins`. For a
    /// standalone [`HttpClient`], only to `client_certificate_origins`.
    ///
    /// It can't be used with `additional_root_certificates` or
    /// `disable_built_in_root_certificates`.
    #[uniffi(default = None)]
    pub client_certificate: Option<Arc<ClientCertificate>>,
    /// URLs of additional origins to which `client_certificate` may be
    /// presented. Only `https` URLs are used, their path is ignored.
    #[uniffi(default = None)]
    pub client_certificate_origins: Option<Vec<String>>,
}

impl From<HttpSettings> for matrix_sdk::HttpSettings {
    fn from(value: HttpSettings) -> Self {
        let mut settings = Self::default();
        settings.disable_ssl_verification = value.disable_ssl_verification;
        settings.proxy = value.proxy;
        settings.user_agent = value.user_agent;
        settings.additional_root_certificates = value
            .additional_root_certificates
            .unwrap_or_default()
            .into_iter()
            .map(|cert| cert.inner.clone())
            .collect();
        settings.disable_built_in_root_certificates = value.disable_built_in_root_certificates;
        settings.client_certificate = value.client_certificate.map(|cert| cert.inner.clone());
        settings.client_certificate_origins = value
            .client_certificate_origins
            .unwrap_or_default()
            .into_iter()
            .filter_map(|url| {
                Url::parse(&url)
                    .inspect_err(|error| {
                        warn!("Ignoring invalid client certificate origin {url}: {error}");
                    })
                    .ok()
            })
            .collect();
        settings
    }
}

/// A TLS client certificate, presented to the homeserver if it requires
/// mutual TLS (mTLS).
#[derive(uniffi::Object)]
pub struct ClientCertificate {
    pub(crate) inner: matrix_sdk::ClientCertificate,
}

#[matrix_sdk_ffi_macros::export]
impl ClientCertificate {
    /// Load a client certificate from PEM data, containing the certificate
    /// chain, starting with the certificate of the client, and its
    /// unencrypted private key.
    #[uniffi::constructor]
    pub fn from_pem(pem: Vec<u8>) -> Result<Self, ClientCertificateError> {
        Ok(Self { inner: matrix_sdk::ClientCertificate::from_pem(&pem)? })
    }

    /// Use a client certificate whose private key is kept by the platform,
    /// for example in the iOS Keychain or the Android KeyChain.
    ///
    /// `certificate_chain` contains the DER-encoded certificates, starting
    /// with the certificate of the client. `signer` signs with the private
    /// key during the TLS handshakes.
    #[uniffi::constructor]
    pub fn with_signer(
        certificate_chain: Vec<Vec<u8>>,
        signer: Box<dyn ClientCertificateSigner>,
    ) -> Result<Self, ClientCertificateError> {
        let signer = Arc::new(ClientCertificateSignerBridge(signer));
        Ok(Self { inner: matrix_sdk::ClientCertificate::with_signer(certificate_chain, signer)? })
    }
}

/// Signs with the private key of a [`ClientCertificate`] created with
/// [`ClientCertificate::with_signer()`].
#[matrix_sdk_ffi_macros::export(callback_interface)]
pub trait ClientCertificateSigner: SyncOutsideWasm + SendOutsideWasm {
    /// Sign `message` with the private key, using `algorithm`.
    ///
    /// `message` is the full message to sign, not a digest. This is called
    /// during the TLS handshakes, on a background thread.
    fn sign(
        &self,
        algorithm: ClientCertificateSignatureAlgorithm,
        message: Vec<u8>,
    ) -> Result<Vec<u8>, ClientCertificateError>;
}

struct ClientCertificateSignerBridge(Box<dyn ClientCertificateSigner>);

impl fmt::Debug for ClientCertificateSignerBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCertificateSignerBridge").finish_non_exhaustive()
    }
}

impl matrix_sdk::ClientCertificateSigner for ClientCertificateSignerBridge {
    fn sign(
        &self,
        algorithm: matrix_sdk::ClientCertificateSignatureAlgorithm,
        message: &[u8],
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        let algorithm = ClientCertificateSignatureAlgorithm::try_from(algorithm)?;
        Ok(self.0.sign(algorithm, message.to_vec())?)
    }
}

/// A signature algorithm used to prove the possession of the private key of a
/// [`ClientCertificate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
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

impl TryFrom<matrix_sdk::ClientCertificateSignatureAlgorithm>
    for ClientCertificateSignatureAlgorithm
{
    type Error = ClientCertificateError;

    fn try_from(
        value: matrix_sdk::ClientCertificateSignatureAlgorithm,
    ) -> Result<Self, Self::Error> {
        use matrix_sdk::ClientCertificateSignatureAlgorithm as Sdk;

        Ok(match value {
            Sdk::RsaPkcs1Sha256 => Self::RsaPkcs1Sha256,
            Sdk::RsaPkcs1Sha384 => Self::RsaPkcs1Sha384,
            Sdk::RsaPkcs1Sha512 => Self::RsaPkcs1Sha512,
            Sdk::RsaPssSha256 => Self::RsaPssSha256,
            Sdk::RsaPssSha384 => Self::RsaPssSha384,
            Sdk::RsaPssSha512 => Self::RsaPssSha512,
            Sdk::EcdsaP256Sha256 => Self::EcdsaP256Sha256,
            Sdk::EcdsaP384Sha384 => Self::EcdsaP384Sha384,
            Sdk::EcdsaP521Sha512 => Self::EcdsaP521Sha512,
            Sdk::Ed25519 => Self::Ed25519,
            algorithm => {
                return Err(ClientCertificateError::Unsupported {
                    msg: format!("unsupported signature algorithm {algorithm:?}"),
                });
            }
        })
    }
}

/// An error when creating or using a [`ClientCertificate`].
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ClientCertificateError {
    /// The certificate is missing or invalid.
    #[error("invalid client certificate: {msg}")]
    InvalidCertificate { msg: String },
    /// The private key is missing, encrypted, invalid or doesn't match the
    /// certificate.
    #[error("invalid private key: {msg}")]
    InvalidPrivateKey { msg: String },
    /// The type of key or the configuration of the client is not supported.
    #[error("unsupported client certificate: {msg}")]
    Unsupported { msg: String },
    /// The signer failed to sign with the private key.
    #[error("failed to sign with the private key: {msg}")]
    Signing { msg: String },
    /// Another error.
    #[error("client certificate error: {msg}")]
    Generic { msg: String },
}

impl From<matrix_sdk::ClientCertificateError> for ClientCertificateError {
    fn from(error: matrix_sdk::ClientCertificateError) -> Self {
        use matrix_sdk::ClientCertificateError as Sdk;

        let msg = error.to_string();
        match error {
            Sdk::MissingCertificate | Sdk::InvalidPem(_) | Sdk::InvalidCertificate(_) => {
                Self::InvalidCertificate { msg }
            }
            Sdk::MissingPrivateKey | Sdk::InvalidPrivateKey(_) => Self::InvalidPrivateKey { msg },
            Sdk::UnsupportedKeyType | Sdk::UnsupportedRootCertificates | Sdk::CustomHttpClient => {
                Self::Unsupported { msg }
            }
            _ => Self::Generic { msg },
        }
    }
}

impl From<UnexpectedUniFFICallbackError> for ClientCertificateError {
    fn from(error: UnexpectedUniFFICallbackError) -> Self {
        Self::Signing { msg: error.to_string() }
    }
}

#[derive(uniffi::Object)]
pub struct HttpCertificate {
    inner: Certificate,
}

#[matrix_sdk_ffi_macros::export]
impl HttpCertificate {
    #[uniffi::constructor]
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, HttpClientError> {
        // We don't really know what type of certificate we may get
        // here, so let's try first one type, then the other.
        let inner = Certificate::from_der(&bytes).or_else(|der_error| {
            Certificate::from_pem(&bytes).map_err(|pem_error| {
                HttpClientError::FailedToFormatCertificate {
                    der_error: der_error.to_string(),
                    pem_error: pem_error.to_string(),
                }
            })
        })?;
        Ok(Self { inner })
    }
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum HttpClientError {
    #[error("Failed to add a root certificate as DER ({der_error}) or PEM ({pem_error})")]
    FailedToFormatCertificate { der_error: String, pem_error: String },
    #[error("Failed to create HTTP client from settings: {error}")]
    HttpClientCreation { error: String },
    #[error("Failed to get URL content from url: {msg}")]
    GetUrl {
        msg: String,
        /// The HTTP status code of the response, if the server responded with
        /// an error. `None` if the request failed before getting a response.
        status_code: Option<u16>,
        /// The body of the response, if the server responded with an error.
        details: Option<String>,
    },
    #[error("Failed to parse {url} as a URL: {msg}")]
    FailedToFormatUrl { url: String, msg: String },
}

impl HttpClientError {
    fn from_get_url_error(error: HttpError) -> Self {
        let api_error = error.as_client_api_error();
        let status_code = api_error.map(|api_error| api_error.status_code.as_u16());
        let details = api_error.and_then(|api_error| match &api_error.body {
            ErrorBody::Standard(body) => serde_json::to_string(body).ok(),
            ErrorBody::Json(json) => Some(json.to_string()),
            ErrorBody::NotJson { bytes, .. } => Some(String::from_utf8_lossy(bytes).into_owned()),
        });

        Self::GetUrl { msg: error.to_string(), status_code, details }
    }
}
