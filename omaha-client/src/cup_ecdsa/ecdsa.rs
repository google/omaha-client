// Copyright 2022 The Fuchsia Authors
//
// Licensed under a BSD-style license <LICENSE-BSD>, Apache License, Version 2.0
// <LICENSE-APACHE or https://www.apache.org/licenses/LICENSE-2.0>, or the MIT
// license <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your option.
// This file may not be copied, modified, or distributed except according to
// those terms.

use super::StandardCupv2Handler;
use p256::ecdsa::DerSignature;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// P-256 verifying key wrapper that encodes as SPKI PEM with serde and
/// verifies DER-encoded ECDSA signatures.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EcdsaPublicKey(pub p256::ecdsa::VerifyingKey);

pub type PublicKey = EcdsaPublicKey;
pub type EcdsaCupv2Handler = StandardCupv2Handler<EcdsaPublicKey, DerSignature>;

impl From<p256::ecdsa::VerifyingKey> for EcdsaPublicKey {
    fn from(key: p256::ecdsa::VerifyingKey) -> Self {
        Self(key)
    }
}

impl From<EcdsaPublicKey> for p256::ecdsa::VerifyingKey {
    fn from(key: EcdsaPublicKey) -> Self {
        key.0
    }
}

impl std::str::FromStr for EcdsaPublicKey {
    type Err = <p256::ecdsa::VerifyingKey as std::str::FromStr>::Err;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

impl<'de> Deserialize<'de> for EcdsaPublicKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        from_pem(deserializer).map(Self)
    }
}

impl Serialize for EcdsaPublicKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        to_pem(&self.0, serializer)
    }
}

impl signature::Verifier<DerSignature> for EcdsaPublicKey {
    fn verify(&self, msg: &[u8], signature: &DerSignature) -> Result<(), signature::Error> {
        self.0.verify(msg, signature)
    }
}

fn from_pem<'de, D>(deserializer: D) -> Result<p256::ecdsa::VerifyingKey, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de;
    let s = String::deserialize(deserializer)?;
    s.parse().map_err(de::Error::custom)
}

fn to_pem<S>(public_key: &p256::ecdsa::VerifyingKey, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    use pkcs8::EncodePublicKey;
    use serde::ser;
    serializer.serialize_str(
        &elliptic_curve::PublicKey::from(public_key)
            .to_public_key_pem(pkcs8::LineEnding::LF)
            .map_err(ser::Error::custom)?,
    )
}

pub mod test_support {
    use super::super::{
        PublicKeyAndId, PublicKeyId, PublicKeys, RequestMetadata, StandardCupv2Handler,
        make_transaction_hash, test_support::make_default_public_key_id_for_test,
    };
    use super::{EcdsaCupv2Handler, PublicKey};
    use p256::ecdsa::SigningKey;
    use std::str::FromStr;

    pub const RAW_PRIVATE_KEY_FOR_TEST: &str = include_str!("../testing_keys/test_private_key.pem");
    pub const RAW_PUBLIC_KEY_FOR_TEST: &str = include_str!("../testing_keys/test_public_key.pem");

    pub fn make_default_private_key_for_test() -> SigningKey {
        SigningKey::from_str(RAW_PRIVATE_KEY_FOR_TEST).unwrap()
    }
    pub fn make_default_public_key_for_test() -> PublicKey {
        PublicKey::from_str(RAW_PUBLIC_KEY_FOR_TEST).unwrap()
    }

    pub fn make_keys_for_test() -> (SigningKey, PublicKey) {
        (make_default_private_key_for_test(), make_default_public_key_for_test())
    }

    pub fn make_public_keys_for_test(
        public_key_id: PublicKeyId,
        public_key: PublicKey,
    ) -> PublicKeys<PublicKey> {
        PublicKeys {
            latest: PublicKeyAndId { id: public_key_id, key: public_key },
            historical: vec![],
        }
    }

    pub fn make_default_public_keys_for_test() -> PublicKeys<PublicKey> {
        let (_priv_key, public_key) = make_keys_for_test();
        make_public_keys_for_test(make_default_public_key_id_for_test(), public_key)
    }

    pub fn make_default_json_public_keys_for_test() -> serde_json::Value {
        serde_json::json!({
            "latest": {
                "id": make_default_public_key_id_for_test(),
                "key": RAW_PUBLIC_KEY_FOR_TEST,
            },
            "historical": []
        })
    }
    pub fn make_cup_handler_for_test() -> EcdsaCupv2Handler {
        let (_signing_key, public_key) = make_keys_for_test();
        let public_keys =
            make_public_keys_for_test(make_default_public_key_id_for_test(), public_key);
        StandardCupv2Handler::new(public_keys)
    }

    pub fn make_expected_signature_for_test(
        signing_key: &SigningKey,
        request_metadata: &RequestMetadata,
        response_body: &[u8],
    ) -> Vec<u8> {
        use signature::Signer;
        let transaction_hash = make_transaction_hash(
            &request_metadata.request_body,
            response_body,
            &request_metadata.public_key_id,
            &request_metadata.nonce,
        );
        let sig: ::ecdsa::Signature<p256::NistP256> = signing_key.sign(&transaction_hash);
        sig.to_der().as_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        CupVerificationError, Cupv2RequestHandler, PublicKeyAndId, PublicKeyId, PublicKeys,
        RequestMetadata, test_support,
    };
    use super::{EcdsaCupv2Handler, PublicKey};
    use crate::{
        protocol::request::{Request, RequestWrapper},
        request_builder::Intermediate,
    };
    use assert_matches::assert_matches;
    use http::Response;
    use hyper::header::ETAG;
    use p256::ecdsa::SigningKey;
    use sha2::{Digest, Sha256};
    use url::Url;

    #[test]
    fn test_standard_cup_handler_decorate() -> Result<(), anyhow::Error> {
        let (_, public_key) = test_support::make_keys_for_test();
        let public_key_id = PublicKeyId::from(42);
        let public_keys =
            test_support::make_public_keys_for_test(public_key_id.clone(), public_key);
        let cup_handler = EcdsaCupv2Handler::new(public_keys);

        let mut intermediate =
            test_support::make_standard_intermediate_for_test(Request::default());

        let request_metadata = cup_handler.decorate_request(&mut intermediate)?;

        // check cup2key value newly set on request.
        let cup2key_value: String = Url::parse(&intermediate.uri)?
            .query_pairs()
            .find_map(|(k, v)| if k == "cup2key" { Some(v) } else { None })
            .unwrap()
            .to_string();

        let (public_key_decimal, nonce_hex) = cup2key_value.split_once(':').unwrap();
        assert_eq!(public_key_decimal, public_key_id.to_string());
        assert_eq!(nonce_hex, request_metadata.nonce.to_string());
        // Assert that the nonce is being generated randomly inline (i.e. not the default value).
        assert_ne!(request_metadata.nonce, [0_u8; 32].into());

        Ok(())
    }

    #[test]
    fn test_standard_cup_handler_decorate_ipv6_link_local() -> Result<(), anyhow::Error> {
        let (_, public_key) = test_support::make_keys_for_test();
        let public_key_id = PublicKeyId::from(42);
        let public_keys =
            test_support::make_public_keys_for_test(public_key_id.clone(), public_key);
        let cup_handler = EcdsaCupv2Handler::new(public_keys);

        let mut intermediate = Intermediate {
            uri: "http://[::1%eth0]".to_string(),
            headers: [].into(),
            body: RequestWrapper { request: Request::default() },
        };

        let request_metadata = cup_handler.decorate_request(&mut intermediate)?;

        assert_eq!(
            intermediate.uri,
            format!("http://[::1%eth0]/?cup2key={}:{}", public_key_id, request_metadata.nonce,)
        );

        // Assert that the nonce is being generated randomly inline (i.e. not the default value).
        assert_ne!(request_metadata.nonce, [0_u8; 32].into());

        Ok(())
    }

    #[test]
    fn test_verify_response_missing_etag_header() -> Result<(), anyhow::Error> {
        let (_, public_key) = test_support::make_keys_for_test();
        let public_key_id = PublicKeyId::from(12345);
        let public_keys =
            test_support::make_public_keys_for_test(public_key_id.clone(), public_key);

        let cup_handler = EcdsaCupv2Handler::new(public_keys);

        let mut intermediate =
            test_support::make_standard_intermediate_for_test(Request::default());
        let request_metadata = cup_handler.decorate_request(&mut intermediate)?;

        // No .header(ETAG, <val>), which is a problem.
        let response: Response<Vec<u8>> =
            hyper::Response::builder().status(200).body("foo".as_bytes().to_vec())?;

        assert_matches!(
            cup_handler.verify_response(&request_metadata, &response, &public_key_id),
            Err(CupVerificationError::EtagHeaderMissing)
        );
        Ok(())
    }

    #[test]
    fn test_verify_response_malformed_etag_header() -> Result<(), anyhow::Error> {
        let (_, public_key) = test_support::make_keys_for_test();
        let public_key_id = PublicKeyId::from(12345);
        let public_keys =
            test_support::make_public_keys_for_test(public_key_id.clone(), public_key);
        let cup_handler = EcdsaCupv2Handler::new(public_keys);

        let mut intermediate =
            test_support::make_standard_intermediate_for_test(Request::default());
        let request_metadata = cup_handler.decorate_request(&mut intermediate)?;

        let response: Response<Vec<u8>> = hyper::Response::builder()
            .status(200)
            .header(ETAG, "\u{FEFF}".as_bytes())
            .body("foo".as_bytes().to_vec())?;

        assert_matches!(
            cup_handler.verify_response(&request_metadata, &response, &public_key_id),
            Err(CupVerificationError::EtagNotString(_))
        );
        Ok(())
    }

    #[test]
    fn test_verify_cached_signature_against_message() -> Result<(), anyhow::Error> {
        let (priv_key, public_key) = test_support::make_keys_for_test();
        let response_body = "bar";
        let correct_public_key_id = PublicKeyId::from(24682468);
        let wrong_public_key_id = PublicKeyId::from(12341234);

        let public_keys =
            test_support::make_public_keys_for_test(correct_public_key_id.clone(), public_key);
        let cup_handler = EcdsaCupv2Handler::new(public_keys);
        let mut intermediate =
            test_support::make_standard_intermediate_for_test(Request::default());
        let request_metadata = cup_handler.decorate_request(&mut intermediate)?;
        let expected_request_metadata = RequestMetadata {
            request_body: intermediate.serialize_body()?,
            public_key_id: correct_public_key_id.clone(),
            nonce: request_metadata.nonce,
        };

        let expected_hash = Sha256::digest(&request_metadata.request_body);

        let expected_hash_hex: String = hex::encode(expected_hash);
        let expected_signature = hex::encode(test_support::make_expected_signature_for_test(
            &priv_key,
            &expected_request_metadata,
            response_body.as_bytes(),
        ));

        let wrong_signature = hex::encode(test_support::make_expected_signature_for_test(
            &priv_key,
            &expected_request_metadata,
            b"wrong",
        ));

        for (etag, public_key_id, expected_err) in [
            // This etag doesn't even have the form foo:bar.
            ("bar", &correct_public_key_id, Some(CupVerificationError::EtagMalformed)),
            // This etag has the form foo:bar, but the latter isn't a real hash.
            ("foo:bar", &correct_public_key_id, Some(CupVerificationError::RequestHashMalformed)),
            // This hash is the right length, but doesn't decode to the right value.
            (
                &format!("foo:{}", hex::encode([1; 32])),
                &correct_public_key_id,
                Some(CupVerificationError::RequestHashMismatch),
            ),
            // The hash is the right length and the right value.
            // But the signature is malformed.
            (
                &format!("foo:{expected_hash_hex}"),
                &correct_public_key_id,
                Some(CupVerificationError::SignatureMalformed),
            ),
            // Valid hex, but not a valid DER signature encoding.
            (
                &format!("{}:{}", hex::encode([1; 64]), expected_hash_hex),
                &correct_public_key_id,
                Some(CupVerificationError::SignatureMalformed),
            ),
            // Valid DER signature encoding, but signed over a different body.
            (
                &format!("{wrong_signature}:{expected_hash_hex}"),
                &correct_public_key_id,
                Some(CupVerificationError::SignatureError(signature::Error::new())),
            ),
            // Wrong public key ID.
            (
                &format!("{expected_signature}:{expected_hash_hex}",),
                &wrong_public_key_id,
                Some(CupVerificationError::SpecifiedPublicKeyIdMissing),
            ),
            // Finally, the happy path.
            (&format!("{expected_signature}:{expected_hash_hex}",), &correct_public_key_id, None),
        ] {
            let response: Response<Vec<u8>> = hyper::Response::builder()
                .status(200)
                .header(ETAG, etag)
                .body(response_body.as_bytes().to_vec())?;
            let actual_err =
                cup_handler.verify_response(&request_metadata, &response, public_key_id).err();
            assert_eq!(
                actual_err, expected_err,
                "Received error {actual_err:?}, expected error {expected_err:?}"
            );
        }

        Ok(())
    }

    // Helper method which, given some setup arguments, can produce a valid
    // matching request metadata hash and response. Used in historical
    // verification below.
    fn make_verify_response_arguments(
        request_handler: &impl Cupv2RequestHandler,
        private_key: SigningKey,
        response_body: &str,
    ) -> Result<(RequestMetadata, Response<Vec<u8>>), anyhow::Error> {
        let mut intermediate =
            test_support::make_standard_intermediate_for_test(Request::default());
        let request_metadata = request_handler.decorate_request(&mut intermediate)?;

        let signature = hex::encode(test_support::make_expected_signature_for_test(
            &private_key,
            &request_metadata,
            response_body.as_bytes(),
        ));

        let etag = &format!(
            "{}:{}",
            signature,
            hex::encode(Sha256::digest(&request_metadata.request_body))
        );

        let response: Response<Vec<u8>> = hyper::Response::builder()
            .status(200)
            .header(ETAG, etag)
            .body(response_body.as_bytes().to_vec())?;
        Ok((request_metadata, response))
    }

    #[test]
    fn test_historical_verification() -> Result<(), anyhow::Error> {
        let (private_key_a, public_key_a) = test_support::make_keys_for_test();
        let public_key_id_a = PublicKeyId::from(24682468);
        let response_body_a = "foo";

        let public_keys = PublicKeys {
            latest: PublicKeyAndId { id: public_key_id_a.clone(), key: public_key_a },
            historical: vec![],
        };
        let mut cup_handler = EcdsaCupv2Handler::new(public_keys);
        let (request_metadata_a, response_a) =
            make_verify_response_arguments(&cup_handler, private_key_a, response_body_a)?;
        assert_matches!(
            cup_handler.verify_response(&request_metadata_a, &response_a, &public_key_id_a),
            Ok(_)
        );

        // Now introduce a new set of keys,
        let (private_key_b, public_key_b) = test_support::make_keys_for_test();
        let public_key_id_b = PublicKeyId::from(12341234);
        let response_body_b = "bar";

        // and redefine the cuphandler with new keys and knowledge of historical keys.
        let public_keys = PublicKeys {
            latest: PublicKeyAndId { id: public_key_id_b.clone(), key: public_key_b },
            historical: vec![PublicKeyAndId { id: public_key_id_a.clone(), key: public_key_a }],
        };
        cup_handler = EcdsaCupv2Handler::new(public_keys);

        let (request_metadata_b, response_b) =
            make_verify_response_arguments(&cup_handler, private_key_b, response_body_b)?;
        // and verify that the cup handler can verify a newly generated response,
        assert_matches!(
            cup_handler.verify_response(&request_metadata_b, &response_b, &public_key_id_b),
            Ok(_)
        );

        // as well as a response which has already been generated and stored.
        assert_matches!(
            cup_handler.verify_response(&request_metadata_a, &response_a, &public_key_id_a),
            Ok(_)
        );

        // finally, assert that verification fails if either (1) the hash, (2)
        // the stored response, or (3) the key ID itself is wrong.
        assert!(
            cup_handler
                .verify_response(&request_metadata_a, &response_a, &public_key_id_b)
                .is_err()
        );
        assert!(
            cup_handler
                .verify_response(&request_metadata_a, &response_b, &public_key_id_a)
                .is_err()
        );
        assert!(
            cup_handler
                .verify_response(&request_metadata_b, &response_a, &public_key_id_a)
                .is_err()
        );

        Ok(())
    }

    #[test]
    fn test_deserialize_public_keys() {
        let public_key_and_id: PublicKeyAndId<PublicKey> =
            serde_json::from_value(serde_json::json!(
                {
                     "id": 123,
                     "key": test_support::RAW_PUBLIC_KEY_FOR_TEST,
                }
            ))
            .unwrap();

        assert_eq!(public_key_and_id.key, test_support::make_default_public_key_for_test());
    }

    #[test]
    fn test_publickeys_roundtrip() {
        // Test that serializing and deserializing a PublicKeys struct using
        // from_pem / to_pem results in the same struct.
        let public_keys = test_support::make_default_public_keys_for_test();
        let public_keys_serialized = serde_json::to_string(&public_keys).unwrap();
        let public_keys_reconstituted: PublicKeys<PublicKey> =
            serde_json::from_str(&public_keys_serialized).unwrap();
        assert_eq!(public_keys, public_keys_reconstituted);
    }
}
