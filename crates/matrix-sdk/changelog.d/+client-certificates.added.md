Add support for TLS client certificates, for homeservers that require mutual TLS
(mTLS). A `ClientCertificate` is loaded from PEM data with
`ClientCertificate::from_pem()`, or created with
`ClientCertificate::with_signer()` when its private key is kept by the platform,
like the iOS Keychain or the Android KeyChain, which signs through a
`ClientCertificateSigner`. It is set with `ClientBuilder::client_certificate()`
or `HttpSettings::client_certificate`, and replaced with
`Client::set_client_certificate()`. It is only presented to the origins of the
homeserver: the homeserver URL and the server name given to the builder, the
homeserver discovered from the server name, the server name of the logged-in
user, the OAuth 2.0 authorization server announced by the homeserver, and the
origins added with `ClientBuilder::client_certificate_origins()`. Redirects to
other origins are followed without it, and without the `Authorization` header.
