Add `HttpError::tls_certificate_error()`,
`ClientBuildError::tls_certificate_error()` and
`OAuthError::tls_certificate_error()`, which return a `TlsCertificateError` when
a request failed because the server requires or rejected a client certificate,
because the private key of the client certificate couldn't be used, or because
the certificate of the server isn't trusted. They also recognize the error pages
of nginx when it requires a client certificate. Such requests are no longer
retried.
