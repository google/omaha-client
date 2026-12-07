// Copyright 2022 The Fuchsia Authors
//
// Licensed under a BSD-style license <LICENSE-BSD>, Apache License, Version 2.0
// <LICENSE-APACHE or https://www.apache.org/licenses/LICENSE-2.0>, or the MIT
// license <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your option.
// This file may not be copied, modified, or distributed except according to
// those terms.

#[cfg(feature = "ecdsa")]
mod ecdsa;
#[cfg(feature = "ecdsa")]
pub use self::ecdsa::{EcdsaCupv2Handler, EcdsaPublicKey, PublicKey};

use crate::http_uri_ext::HttpUriExt as _;
use http::{Response, Uri};
use hyper::header::ETAG;
use rand::{Rng, rng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, digest};
pub use signature;
use std::{collections::HashMap, fmt, fmt::Debug, marker::PhantomData};

const X_CUP_SERVER_PROOF: &str = "x-cup-server-proof";

/// Error enum listing different kinds of CUPv2 decoration errors.
#[derive(Debug, thiserror::Error)]
pub enum CupDecorationError {
    #[error("could not serialize request.")]
    SerializationError(#[from] serde_json::Error),
    #[error("could not parse existing URI.")]
    ParseError(#[from] http::uri::InvalidUri),
    #[error("could not append query parameter.")]
    AppendQueryParameterError(#[from] crate::http_uri_ext::Error),
}

/// Error enum listing different kinds of CUPv2 verification errors.
#[derive(Debug, thiserror::Error)]
pub enum CupVerificationError {
    #[error("etag header missing.")]
    EtagHeaderMissing,
    #[error("etag header is not a string.")]
    EtagNotString(hyper::header::ToStrError),
    #[error("etag header is malformed.")]
    EtagMalformed,
    #[error("etag header's request hash is malformed.")]
    RequestHashMalformed,
    #[error("etag header's request hash doesn't match.")]
    RequestHashMismatch,
    #[error("etag header's signature is malformed.")]
    SignatureMalformed,
    #[error("specified public key ID not found in internal map.")]
    SpecifiedPublicKeyIdMissing,
    #[error("could not verify etag header's signature.")]
    SignatureError(#[from] signature::Error),
}

/// Error returned when constructing an invalid [`PublicKeyId`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "public key ID must be non-empty and contain only ASCII unreserved URI characters ([A-Za-z0-9._~-])."
)]
pub struct InvalidPublicKeyId;

/// Identifies a CUP public key (and algorithm for prefixed IDs such as
/// `ML-DSA-44-<version>`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "PublicKeyIdRepr")]
pub struct PublicKeyId(String);

impl PublicKeyId {
    pub fn new(id: impl Into<String>) -> Result<Self, InvalidPublicKeyId> {
        let id = id.into();
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
        {
            return Err(InvalidPublicKeyId);
        }
        Ok(Self(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for PublicKeyId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PublicKeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for PublicKeyId {
    type Err = InvalidPublicKeyId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for PublicKeyId {
    type Error = InvalidPublicKeyId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<&str> for PublicKeyId {
    type Error = InvalidPublicKeyId;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<u64> for PublicKeyId {
    fn from(id: u64) -> Self {
        Self(id.to_string())
    }
}

impl Serialize for PublicKeyId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PublicKeyIdRepr {
    Num(u64),
    Str(String),
}

impl TryFrom<PublicKeyIdRepr> for PublicKeyId {
    type Error = InvalidPublicKeyId;

    fn try_from(repr: PublicKeyIdRepr) -> Result<Self, Self::Error> {
        match repr {
            PublicKeyIdRepr::Num(n) => Ok(Self::from(n)),
            PublicKeyIdRepr::Str(s) => Self::new(s),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicKeyAndId<V> {
    pub key: V,
    pub id: PublicKeyId,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicKeys<V> {
    /// The latest public key will be used when decorating requests.
    pub latest: PublicKeyAndId<V>,
    /// Historical public keys and IDs. May be empty.
    pub historical: Vec<PublicKeyAndId<V>>,
}

#[derive(PartialEq, Eq, Debug, Copy, Clone)]
pub struct Nonce([u8; 32]);

impl From<[u8; 32]> for Nonce {
    fn from(array: [u8; 32]) -> Self {
        Nonce(array)
    }
}
impl From<&[u8; 32]> for Nonce {
    fn from(array: &[u8; 32]) -> Self {
        Nonce(*array)
    }
}

#[allow(clippy::from_over_into)]
impl Into<[u8; 32]> for Nonce {
    fn into(self) -> [u8; 32] {
        self.0
    }
}

impl Default for Nonce {
    fn default() -> Self {
        Self::new()
    }
}

impl Nonce {
    pub fn new() -> Nonce {
        let mut nonce_bits = [0_u8; 32];
        rng().fill(&mut nonce_bits[..]);
        Nonce(nonce_bits)
    }
}

impl fmt::Display for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(self.0))
    }
}

/// RequestMetadata is a request decoration return type, containing request internals.
///
/// Clients of this library can call .hash() and store/retrieve the hash, or they
/// can inspect the request, public key ID, nonce used if necessary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestMetadata {
    pub request_body: Vec<u8>,
    pub public_key_id: PublicKeyId,
    pub nonce: Nonce,
}

/// An interface to an under-construction server request, providing read/write
/// access to the URI and read access to the serialized request body.
pub trait CupRequest {
    /// Get the request URI.
    fn get_uri(&self) -> &str;
    /// Set a new request URI.
    fn set_uri(&mut self, uri: String);
    /// Get a serialized copy of the request body.
    fn get_serialized_body(&self) -> serde_json::Result<Vec<u8>>;
}

// General trait for a decorator which knows how to decorate and verify CUPv2
// requests.
pub trait Cupv2RequestHandler {
    /// Decorate an outgoing client request with query parameters `cup2key`.
    /// Returns a struct of request metadata, the hash of which can be stored and
    /// used later.
    fn decorate_request(
        &self,
        request: &mut impl CupRequest,
    ) -> Result<RequestMetadata, CupDecorationError>;

    /// Examines an incoming server response with a CUP proof header
    /// (`X-Cup-Server-Proof` or `ETag`). Returns an error if the response is
    /// not authentic.
    fn verify_response(
        &self,
        request_metadata: &RequestMetadata,
        resp: &Response<Vec<u8>>,
        public_key_id: &PublicKeyId,
    ) -> Result<Vec<u8>, CupVerificationError>;
}

// General trait for something which can verify CUPv2 signatures.
pub trait Cupv2Verifier {
    /// The same behavior as verify_response, but designed for verifying stored
    /// signatures which are not hyper-aware.
    fn verify_response_with_signature(
        &self,
        signature: &[u8],
        request_body: &[u8],
        response_body: &[u8],
        public_key_id: &PublicKeyId,
        nonce: &Nonce,
    ) -> Result<(), CupVerificationError>;
}

pub trait Cupv2Handler: Cupv2RequestHandler + Cupv2Verifier {}

impl<T> Cupv2Handler for T where T: Cupv2RequestHandler + Cupv2Verifier {}

// Default Cupv2Handler, generic over any `signature::Verifier`.
pub struct StandardCupv2Handler<V, S> {
    /// Device-wide map from public key ID to public key. Should be ingested at
    /// startup. This map should never be empty.
    parameters_by_id: HashMap<PublicKeyId, V>,
    latest_public_key_id: PublicKeyId,
    _signature: PhantomData<fn(&S)>,
}

impl<V: Debug, S> Debug for StandardCupv2Handler<V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandardCupv2Handler")
            .field("parameters_by_id", &self.parameters_by_id)
            .field("latest_public_key_id", &self.latest_public_key_id)
            .finish()
    }
}

impl<V, S> StandardCupv2Handler<V, S>
where
    V: signature::Verifier<S>,
    S: for<'a> TryFrom<&'a [u8]>,
{
    /// Constructor for the standard CUPv2 handler.
    pub fn new(public_keys: PublicKeys<V>) -> Self {
        let latest_public_key_id = public_keys.latest.id.clone();
        let parameters_by_id = std::iter::once(public_keys.latest)
            .chain(public_keys.historical)
            .map(|k| (k.id, k.key))
            .collect();
        Self { parameters_by_id, latest_public_key_id, _signature: PhantomData }
    }
}

impl<V, S> Cupv2RequestHandler for StandardCupv2Handler<V, S>
where
    V: signature::Verifier<S>,
    S: for<'a> TryFrom<&'a [u8]>,
{
    fn decorate_request(
        &self,
        request: &mut impl CupRequest,
    ) -> Result<RequestMetadata, CupDecorationError> {
        // Per
        // https://github.com/google/omaha/blob/master/doc/ClientUpdateProtocolEcdsa.md#top-level-description,
        //
        // formatting is “cup2key=<key_id>:<nonce>” where the first parameter
        // identifies the public key (and algorithm), and the second is the
        // client freshness nonce.

        let public_key_id = self.latest_public_key_id.clone();

        let nonce = Nonce::new();

        let uri: Uri = request.get_uri().parse()?;
        let uri = uri.append_query_parameter("cup2key", &format!("{public_key_id}:{nonce}"))?;
        request.set_uri(uri.to_string());

        Ok(RequestMetadata { request_body: request.get_serialized_body()?, public_key_id, nonce })
    }

    fn verify_response(
        &self,
        request_metadata: &RequestMetadata,
        resp: &Response<Vec<u8>>,
        public_key_id: &PublicKeyId,
    ) -> Result<Vec<u8>, CupVerificationError> {
        // Per
        // https://github.com/google/omaha/blob/master/doc/ClientUpdateProtocolEcdsa.md#top-level-description,
        //
        // The client receives the response XML, observed client hash, and ECDSA
        // signature. It concatenates its copy of the request hash to the
        // response XML, and attempts to verify the ECDSA signature using its
        // public key. If the signature does not match, the client recognizes
        // that the server response has been tampered in transit, and rejects
        // the exchange.
        //
        // The client then compares the SHA-256 hash in the response to the
        // original hash of the request. If the hashes do not match, the client
        // recognizes that the request has been tampered in transit, and rejects
        // the exchange.

        let etag_header = extract_server_proof(resp.headers())?;

        let (encoded_signature, hex_hash): (&str, &str) =
            etag_header.split_once(':').ok_or(CupVerificationError::EtagMalformed)?;

        let actual_hash =
            &hex::decode(hex_hash).map_err(|_| CupVerificationError::RequestHashMalformed)?;

        let request_body_hash = Sha256::digest(&request_metadata.request_body);
        if *request_body_hash != *actual_hash {
            return Err(CupVerificationError::RequestHashMismatch);
        }

        let signature =
            hex::decode(encoded_signature).map_err(|_| CupVerificationError::SignatureMalformed)?;

        let () = self.verify_response_with_signature(
            &signature,
            &request_metadata.request_body,
            resp.body(),
            public_key_id,
            &request_metadata.nonce,
        )?;

        Ok(signature)
    }
}

pub fn make_transaction_hash(
    request_body: &[u8],
    response_body: &[u8],
    public_key_id: &PublicKeyId,
    nonce: &Nonce,
) -> digest::Output<Sha256> {
    let request_hash = Sha256::digest(request_body);
    let response_hash = Sha256::digest(response_body);
    let cup2_urlparam = format!("{public_key_id}:{nonce}");

    let mut hasher = Sha256::new();
    hasher.update(request_hash);
    hasher.update(response_hash);
    hasher.update(cup2_urlparam);
    hasher.finalize()
}

impl<V, S> Cupv2Verifier for StandardCupv2Handler<V, S>
where
    V: signature::Verifier<S>,
    S: for<'a> TryFrom<&'a [u8]>,
{
    fn verify_response_with_signature(
        &self,
        signature: &[u8],
        request_body: &[u8],
        response_body: &[u8],
        public_key_id: &PublicKeyId,
        nonce: &Nonce,
    ) -> Result<(), CupVerificationError> {
        let transaction_hash =
            make_transaction_hash(request_body, response_body, public_key_id, nonce);

        let public_key = self
            .parameters_by_id
            .get(public_key_id)
            .ok_or(CupVerificationError::SpecifiedPublicKeyIdMissing)?;
        let signature =
            S::try_from(signature).map_err(|_| CupVerificationError::SignatureMalformed)?;
        Ok(public_key.verify(&transaction_hash, &signature)?)
    }
}

// Prefer X-Cup-Server-Proof over a weak ETag, then a strong ETag.
// See https://chromium.googlesource.com/chromium/src.git/+/master/docs/updater/cup.md#http-implementation
fn extract_server_proof(headers: &http::HeaderMap) -> Result<&str, CupVerificationError> {
    if let Some(proof) = headers.get(X_CUP_SERVER_PROOF) {
        let s = proof.to_str().map_err(CupVerificationError::EtagNotString)?;
        if !s.is_empty() {
            return Ok(s);
        }
    }
    let mut first_etag = None;
    for value in headers.get_all(ETAG) {
        let s = value.to_str().map_err(CupVerificationError::EtagNotString)?;
        if let Some(inner) = s.strip_prefix("W/\"").and_then(|s| s.strip_suffix('\"')) {
            return Ok(inner);
        }
        first_etag.get_or_insert(s);
    }
    first_etag.map(parse_etag).ok_or(CupVerificationError::EtagHeaderMissing)
}

fn parse_etag(etag: &str) -> &str {
    // ETag headers are wrapped in double quotes, and can optionally have a W/
    // prefix. Examples:
    //     ETag: "33a64df551425fcc55e4d42a148795d9f25f89d4"
    //     ETag: W/"0815"
    match etag.as_bytes() {
        // If W/".." is present, strip this prefix and the trailing quote.
        //
        // NB: Since the &str is valid utf8, removing bytes results in a valid
        // byte sequence which can be reconstituted into a utf8 without
        // checking.
        [b'W', b'/', b'\"', inner @ .., b'\"'] => unsafe { std::str::from_utf8_unchecked(inner) },
        // If only ".." is present, strip the surrounding quotes.
        [b'\"', inner @ .., b'\"'] => unsafe { std::str::from_utf8_unchecked(inner) },
        // Otherwise, leave the str unchanged.
        _ => etag,
    }
}

pub mod test_support {
    #[cfg(feature = "ecdsa")]
    pub use super::ecdsa::test_support::*;
    use super::*;
    use crate::{
        protocol::request::{Request, RequestWrapper},
        request_builder::Intermediate,
    };

    pub fn make_default_public_key_id_for_test() -> PublicKeyId {
        PublicKeyId::from(123456789)
    }

    // Mock Cupv2Handler which can be used to fail at request decoration or verification.
    pub struct MockCupv2Handler {
        decoration_error: fn() -> Option<CupDecorationError>,
        verification_error: fn() -> Option<CupVerificationError>,
    }
    impl MockCupv2Handler {
        pub fn new() -> MockCupv2Handler {
            MockCupv2Handler {
                decoration_error: || None::<CupDecorationError>,
                verification_error: || None::<CupVerificationError>,
            }
        }
        pub fn set_decoration_error(
            mut self,
            e: fn() -> Option<CupDecorationError>,
        ) -> MockCupv2Handler {
            self.decoration_error = e;
            self
        }
        pub fn set_verification_error(
            mut self,
            e: fn() -> Option<CupVerificationError>,
        ) -> MockCupv2Handler {
            self.verification_error = e;
            self
        }
    }

    impl Default for MockCupv2Handler {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Cupv2RequestHandler for MockCupv2Handler {
        fn decorate_request(
            &self,
            _request: &mut impl CupRequest,
        ) -> Result<RequestMetadata, CupDecorationError> {
            match (self.decoration_error)() {
                Some(e) => Err(e),
                None => Ok(RequestMetadata {
                    request_body: vec![],
                    public_key_id: PublicKeyId::from(0),
                    nonce: [0u8; 32].into(),
                }),
            }
        }

        fn verify_response(
            &self,
            request_metadata: &RequestMetadata,
            resp: &Response<Vec<u8>>,
            public_key_id: &PublicKeyId,
        ) -> Result<Vec<u8>, CupVerificationError> {
            let signature = vec![];
            let () = self.verify_response_with_signature(
                &signature,
                &request_metadata.request_body,
                resp.body(),
                public_key_id,
                &request_metadata.nonce,
            )?;
            Ok(signature)
        }
    }

    impl Cupv2Verifier for MockCupv2Handler {
        fn verify_response_with_signature(
            &self,
            _signature: &[u8],
            _request_body: &[u8],
            _response_body: &[u8],
            _public_key_id: &PublicKeyId,
            _nonce: &Nonce,
        ) -> Result<(), CupVerificationError> {
            match (self.verification_error)() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
    }

    pub fn make_standard_intermediate_for_test(request: Request) -> Intermediate {
        Intermediate {
            uri: "http://fuchsia.dev".to_string(),
            headers: [].into(),
            body: RequestWrapper { request },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::request::Request;
    use assert_matches::assert_matches;

    // For testing only, it is useful to compute equality for CupVerificationError enums.
    impl PartialEq for CupVerificationError {
        fn eq(&self, other: &Self) -> bool {
            format!("{self:?}") == format!("{other:?}")
        }
    }

    #[test]
    fn test_parse_etag() {
        // W/ prefix
        assert_eq!(parse_etag("W/\"foo\""), "foo");
        assert_eq!(parse_etag("W/\"thing-\"with\"-quotes\""), "thing-\"with\"-quotes");
        assert_eq!(parse_etag("W/\"\""), "");
        // only surrounding quotes
        assert_eq!(parse_etag("\"foo\""), "foo");
        assert_eq!(parse_etag("\"thing-\"with\"-quotes\""), "thing-\"with\"-quotes",);
        assert_eq!(parse_etag("\"\""), "");
        // otherwise, left unchanged
        for v in ["foo", "1", "W", "W\"", "W/\"", "W/", "w/\"bar\"", "W/'bar'", ""] {
            //
            assert_eq!(parse_etag(v), v);
        }
    }

    #[test]
    fn test_extract_server_proof_precedence() {
        let mut headers = http::HeaderMap::new();
        headers.append(ETAG, "\"strong\"".parse().unwrap());
        assert_eq!(extract_server_proof(&headers).unwrap(), "strong");

        headers.append(ETAG, "W/\"weak\"".parse().unwrap());
        assert_eq!(extract_server_proof(&headers).unwrap(), "weak");

        headers.insert(X_CUP_SERVER_PROOF, "".parse().unwrap());
        assert_eq!(extract_server_proof(&headers).unwrap(), "weak");

        headers.insert(X_CUP_SERVER_PROOF, "proof".parse().unwrap());
        assert_eq!(extract_server_proof(&headers).unwrap(), "proof");
    }

    #[test]
    fn test_public_key_id_validation_and_serde() {
        for invalid in ["", "a:b", "a&evil=1", "a#frag", "a+b", "a%41", "a b"] {
            assert_eq!(PublicKeyId::new(invalid), Err(InvalidPublicKeyId), "{invalid:?}");
        }
        let pqc_id: PublicKeyId = serde_json::from_str("\"ML-DSA-44-16\"").unwrap();
        assert_eq!(pqc_id.as_str(), "ML-DSA-44-16");
        let legacy_id: PublicKeyId = serde_json::from_str("123").unwrap();
        assert_eq!(legacy_id, PublicKeyId::from(123));
        let i64_id = PublicKeyId::deserialize(serde::de::value::I64Deserializer::<
            serde::de::value::Error,
        >::new(42))
        .unwrap();
        assert_eq!(i64_id, PublicKeyId::from(42));
        assert!(serde_json::from_str::<PublicKeyId>("-1").is_err());
    }

    #[test]
    fn test_generic_verifier_with_prefixed_key_id() -> Result<(), anyhow::Error> {
        struct TypedSig([u8; 32]);
        impl TryFrom<&[u8]> for TypedSig {
            type Error = signature::Error;
            fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
                bytes.try_into().map(Self).map_err(|_| signature::Error::new())
            }
        }
        struct FakeMlDsa;
        impl signature::Verifier<TypedSig> for FakeMlDsa {
            fn verify(&self, msg: &[u8], sig: &TypedSig) -> Result<(), signature::Error> {
                (sig.0 == msg).then_some(()).ok_or_else(signature::Error::new)
            }
        }
        struct FakeEcdsa;
        impl signature::Verifier<Vec<u8>> for FakeEcdsa {
            fn verify(&self, msg: &[u8], sig: &Vec<u8>) -> Result<(), signature::Error> {
                (sig.as_slice().strip_prefix(b"\x30") == Some(msg))
                    .then_some(())
                    .ok_or_else(signature::Error::new)
            }
        }
        enum MixedVerifier {
            MlDsa(FakeMlDsa),
            Ecdsa(FakeEcdsa),
        }
        impl signature::Verifier<Vec<u8>> for MixedVerifier {
            fn verify(&self, msg: &[u8], sig: &Vec<u8>) -> Result<(), signature::Error> {
                match self {
                    Self::MlDsa(v) => v.verify(msg, &TypedSig::try_from(sig.as_slice())?),
                    Self::Ecdsa(v) => v.verify(msg, sig),
                }
            }
        }

        let latest_id = PublicKeyId::new("ML-DSA-44-16")?;
        let historical_id = PublicKeyId::from(15);

        // Single-algorithm handler using a typed signature implementing TryFrom<&[u8]>.
        let typed_handler = StandardCupv2Handler::new(PublicKeys {
            latest: PublicKeyAndId { id: latest_id.clone(), key: FakeMlDsa },
            historical: vec![],
        });
        // Mixed-algorithm handler dispatching across two distinct verifier types.
        let mixed_handler = StandardCupv2Handler::new(PublicKeys {
            latest: PublicKeyAndId { id: latest_id.clone(), key: MixedVerifier::MlDsa(FakeMlDsa) },
            historical: vec![PublicKeyAndId {
                id: historical_id.clone(),
                key: MixedVerifier::Ecdsa(FakeEcdsa),
            }],
        });

        let mut intermediate =
            test_support::make_standard_intermediate_for_test(Request::default());
        let metadata = typed_handler.decorate_request(&mut intermediate)?;
        assert_eq!(metadata.public_key_id, latest_id);

        let body = b"ok";
        let sig = make_transaction_hash(&metadata.request_body, body, &latest_id, &metadata.nonce)
            .to_vec();
        let req_hash = hex::encode(Sha256::digest(&metadata.request_body));
        let response = hyper::Response::builder()
            .status(200)
            .header(X_CUP_SERVER_PROOF, format!("{}:{req_hash}", hex::encode(&sig)))
            .body(body.to_vec())?;

        assert_eq!(typed_handler.verify_response(&metadata, &response, &latest_id)?, sig);
        assert_eq!(mixed_handler.verify_response(&metadata, &response, &latest_id)?, sig);
        assert_matches!(
            typed_handler.verify_response_with_signature(
                b"short",
                &metadata.request_body,
                body,
                &latest_id,
                &metadata.nonce,
            ),
            Err(CupVerificationError::SignatureMalformed)
        );

        let mut old_sig = vec![0x30];
        old_sig.extend_from_slice(&make_transaction_hash(
            &metadata.request_body,
            body,
            &historical_id,
            &metadata.nonce,
        ));
        mixed_handler.verify_response_with_signature(
            &old_sig,
            &metadata.request_body,
            body,
            &historical_id,
            &metadata.nonce,
        )?;
        assert_matches!(
            mixed_handler.verify_response_with_signature(
                &sig,
                &metadata.request_body,
                body,
                &historical_id,
                &metadata.nonce,
            ),
            Err(CupVerificationError::SignatureError(_))
        );
        Ok(())
    }
}
