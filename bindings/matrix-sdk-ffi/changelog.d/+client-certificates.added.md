Add support for TLS client certificates, for homeservers that require mutual TLS
(mTLS). A `ClientCertificate` is created with `ClientCertificate::from_pem()`,
or with `ClientCertificate::with_signer()` and a `ClientCertificateSigner`
implemented by the app when the private key is kept by the platform, like the
iOS Keychain or the Android KeyChain. It is set with the new
`HttpSettings::client_certificate` field, extra origins with
`HttpSettings::client_certificate_origins`, and replaced with
`Client::set_client_certificate()`.
