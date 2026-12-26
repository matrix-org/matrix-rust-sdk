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

#![cfg(feature = "rust-x509-verifier-impl")]

//! The default rustls `CryptoProvider` is global to the process, and the unit
//! tests install one. This test needs a process without one, so it lives in its
//! own test binary: don't add tests that install a provider to this file.

use matrix_sdk_crypto::x509::RustRawX509Signer;

#[test]
fn test_creating_signer_without_default_crypto_provider_fails() {
    // The provider is looked up before the PEM data is parsed, so the data is
    // irrelevant here.
    let error = RustRawX509Signer::new_from_pem_data("", "").unwrap_err();

    assert_eq!(error.to_string(), "unable to get default rustls crypto provider");
}
