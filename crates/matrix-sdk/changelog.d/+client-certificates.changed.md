[**breaking**] `HttpError` has a new `ClientCertificate` variant, returned when
the HTTP client presenting the client certificate can't be built.
`HttpSettings` has new public `client_certificate` and
`client_certificate_origins` fields.
