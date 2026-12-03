[**breaking**] Requests that fail because of a certificate now return
`ClientError::TlsCertificate` instead of `ClientError::Generic`, and building a
client returns the new `ClientBuildError::ClientCertificateRequired`,
`ClientCertificateRejected`, `ClientCertificateUnavailable` and
`ServerCertificateUntrusted` variants instead of `ServerUnreachable`, so that
apps can tell the user why the homeserver can't be reached. `OAuthError` has the
same new variants, returned instead of `OAuthError::Generic` when logging in with
OAuth 2.0 fails because of a certificate.
