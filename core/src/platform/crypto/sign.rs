//! Hybrid signatures: Ed25519 and ML-DSA-65 over the same bytes. One counts only when both halves verify.

use aws_lc_rs::signature::{
    ED25519, Ed25519KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, ParsedPublicKey, PqdsaKeyPair,
    PqdsaVerifier,
};
use serde::de::value::MapAccessDeserializer;
use serde::de::{IntoDeserializer as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::domain::Domain;
use crate::goals::run_skills::{decode, encode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Algorithm {
    #[serde(rename = "ed25519")]
    Ed25519,
    #[serde(rename = "ml-dsa-65")]
    MlDsa65,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Signature {
    pub alg: Algorithm,
    pub key_id: String,
    /// Padded base64 in JSON.
    #[serde(serialize_with = "encode")]
    pub bytes: Vec<u8>,
}

/// A derived reader also takes the fields as a list and `alg` as an object. Other readers of the same file would not.
impl<'de> Deserialize<'de> for Signature {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            #[serde(deserialize_with = "name")]
            alg: Algorithm,
            key_id: String,
            #[serde(deserialize_with = "decode")]
            bytes: Vec<u8>,
        }

        fn name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Algorithm, D::Error> {
            Algorithm::deserialize(String::deserialize(deserializer)?.into_deserializer())
        }

        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Signature;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a signature object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Signature, A::Error> {
                let Fields { alg, key_id, bytes } =
                    Fields::deserialize(MapAccessDeserializer::new(map))?;
                Ok(Signature { alg, key_id, bytes })
            }
        }
        deserializer.deserialize_map(Object)
    }
}

/// The Ed25519 half, then the ML-DSA-65 half.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridSignature(pub [Signature; 2]);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignError {
    #[error("the {0:?} key is not usable")]
    Key(Algorithm),
    #[error("could not sign")]
    Sign,
    /// Does not say which half failed.
    #[error("the signature does not match its purpose, message and keys")]
    Refused,
}

/// One half's key, with the id its signatures carry.
#[derive(Clone, Copy)]
pub struct Key<'a> {
    pub id: &'a str,
    /// PKCS#8 for a [`Signer`], the raw public key for a [`Verifier`].
    pub bytes: &'a [u8],
}

pub struct Signer {
    ed25519: (String, Ed25519KeyPair),
    ml_dsa_65: (String, PqdsaKeyPair),
}

impl Signer {
    pub fn new(ed25519: Key<'_>, ml_dsa_65: Key<'_>) -> Result<Self, SignError> {
        let classic = Ed25519KeyPair::from_pkcs8(ed25519.bytes)
            .map_err(|_| SignError::Key(Algorithm::Ed25519))?;
        let quantum = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, ml_dsa_65.bytes)
            .map_err(|_| SignError::Key(Algorithm::MlDsa65))?;
        Ok(Self {
            ed25519: (ed25519.id.to_owned(), classic),
            ml_dsa_65: (ml_dsa_65.id.to_owned(), quantum),
        })
    }

    pub fn sign(&self, domain: Domain, message: &[u8]) -> Result<HybridSignature, SignError> {
        let signed = signed_bytes(domain, message);
        let (classic_id, classic) = &self.ed25519;
        let (quantum_id, quantum) = &self.ml_dsa_65;
        let ed25519 = classic.try_sign(&signed).map_err(|_| SignError::Sign)?;
        let mut ml_dsa_65 = vec![0; ML_DSA_65_SIGNING.signature_len()];
        quantum
            .sign_with_context(&signed, domain.ml_dsa_context(), &mut ml_dsa_65)
            .map_err(|_| SignError::Sign)?;
        Ok(HybridSignature([
            Signature {
                alg: Algorithm::Ed25519,
                key_id: classic_id.clone(),
                bytes: ed25519.as_ref().to_vec(),
            },
            Signature {
                alg: Algorithm::MlDsa65,
                key_id: quantum_id.clone(),
                bytes: ml_dsa_65,
            },
        ]))
    }
}

pub struct Verifier {
    ed25519: (String, ParsedPublicKey),
    ml_dsa_65: (String, PqdsaVerifier),
}

impl Verifier {
    pub fn new(ed25519: Key<'_>, ml_dsa_65: Key<'_>) -> Result<Self, SignError> {
        let classic = ParsedPublicKey::new(&ED25519, ed25519.bytes)
            .map_err(|_| SignError::Key(Algorithm::Ed25519))?;
        let quantum = ParsedPublicKey::new(&ML_DSA_65, ml_dsa_65.bytes)
            .and_then(|key| PqdsaVerifier::new(&key))
            .map_err(|_| SignError::Key(Algorithm::MlDsa65))?;
        Ok(Self {
            ed25519: (ed25519.id.to_owned(), classic),
            ml_dsa_65: (ml_dsa_65.id.to_owned(), quantum),
        })
    }

    pub fn verify(
        &self,
        domain: Domain,
        message: &[u8],
        signature: &HybridSignature,
    ) -> Result<(), SignError> {
        let HybridSignature([ed25519, ml_dsa_65]) = signature;
        let (classic_id, classic) = &self.ed25519;
        let (quantum_id, quantum) = &self.ml_dsa_65;
        let named = (ed25519.alg, &ed25519.key_id) == (Algorithm::Ed25519, classic_id)
            && (ml_dsa_65.alg, &ml_dsa_65.key_id) == (Algorithm::MlDsa65, quantum_id);
        let signed = signed_bytes(domain, message);
        let context = domain.ml_dsa_context();
        if named
            && classic.verify_sig(&signed, &ed25519.bytes).is_ok()
            && quantum
                .verify_with_context(&signed, context, &ml_dsa_65.bytes)
                .is_ok()
        {
            Ok(())
        } else {
            Err(SignError::Refused)
        }
    }
}

/// The NUL ends the domain string, so no string is the start of another.
fn signed_bytes(domain: Domain, message: &[u8]) -> Vec<u8> {
    [domain.as_bytes(), b"\0", message].concat()
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{KeyPair as _, ML_DSA_44_SIGNING};
    use serde_json::{Value, json};

    use super::*;

    struct Keys {
        ed25519: Ed25519KeyPair,
        ml_dsa_65: PqdsaKeyPair,
    }

    impl Keys {
        fn new() -> Self {
            Self {
                ed25519: Ed25519KeyPair::generate().unwrap(),
                ml_dsa_65: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap(),
            }
        }

        fn signer(&self) -> Signer {
            let ed25519 = self.ed25519.to_pkcs8v1().unwrap();
            let ml_dsa_65 = self.ml_dsa_65.to_pkcs8v1().unwrap();
            Signer::new(key("a", ed25519.as_ref()), key("b", ml_dsa_65.as_ref())).unwrap()
        }

        fn verifier(&self) -> Verifier {
            Verifier::new(
                key("a", self.ed25519.public_key().as_ref()),
                key("b", self.ml_dsa_65.public_key().as_ref()),
            )
            .unwrap()
        }
    }

    fn key<'a>(id: &'a str, bytes: &'a [u8]) -> Key<'a> {
        Key { id, bytes }
    }

    #[test]
    fn a_signature_made_for_one_purpose_is_refused_for_every_other() {
        let keys = Keys::new();
        let (signer, verifier) = (keys.signer(), keys.verifier());
        let purposes = [
            Domain::Release,
            Domain::KeySet,
            Domain::VaultCheckpoint,
            Domain::VaultRecord,
        ];
        for made_for in purposes {
            let signature = signer.sign(made_for, b"head").unwrap();
            for used_for in purposes {
                let want = if used_for == made_for {
                    Ok(())
                } else {
                    Err(SignError::Refused)
                };
                assert_eq!(
                    verifier.verify(used_for, b"head", &signature),
                    want,
                    "{made_for:?} as {used_for:?}"
                );
            }
        }
    }

    #[test]
    fn only_the_two_release_strings_leave_the_ml_dsa_context_empty() {
        let keys = Keys::new();
        let quantum = PqdsaVerifier::from(&keys.ml_dsa_65);
        let classic = ParsedPublicKey::new(&ED25519, keys.ed25519.public_key().as_ref()).unwrap();
        let cases: [(Domain, &[u8], &[u8]); 3] = [
            (Domain::Release, b"lina-release-v1\0{}", b""),
            (Domain::KeySet, b"lina-keyset-v1\0{}", b""),
            (
                Domain::VaultCheckpoint,
                b"lina.vault-checkpoint.v1\0{}",
                b"lina.vault-checkpoint.v1",
            ),
        ];
        for (domain, signed, context) in cases {
            let HybridSignature([ed25519, ml_dsa_65]) = keys.signer().sign(domain, b"{}").unwrap();
            classic.verify_sig(signed, &ed25519.bytes).unwrap();
            quantum
                .verify_with_context(signed, context, &ml_dsa_65.bytes)
                .unwrap();
        }
    }

    #[test]
    fn a_signature_needs_both_halves_over_the_message_under_the_named_keys() {
        let (keys, other) = (Keys::new(), Keys::new());
        let (domain, verifier) = (Domain::VaultCheckpoint, keys.verifier());
        let good = keys.signer().sign(domain, b"head").unwrap();
        let foreign = other.signer().sign(domain, b"head").unwrap();
        assert_eq!(verifier.verify(domain, b"head", &good), Ok(()));
        assert_eq!(
            verifier.verify(domain, b"Head", &good),
            Err(SignError::Refused)
        );
        for half in 0..2 {
            let mut changed = good.clone();
            changed.0[half].bytes[7] ^= 1;
            let mut empty = good.clone();
            empty.0[half].bytes.clear();
            let mut renamed = good.clone();
            renamed.0[half].key_id = "c".to_owned();
            let mut relabelled = good.clone();
            relabelled.0[half].alg = good.0[1 - half].alg;
            let mut mixed = good.clone();
            mixed.0[half] = foreign.0[half].clone();
            let mut twice = good.clone();
            twice.0[half] = good.0[1 - half].clone();
            for (bad, why) in [
                (changed, "changed bytes"),
                (empty, "no bytes"),
                (renamed, "another key id"),
                (relabelled, "another algorithm"),
                (mixed, "another key"),
                (twice, "one half twice"),
            ] {
                let got = verifier.verify(domain, b"head", &bad);
                assert_eq!(got, Err(SignError::Refused), "half {half}: {why}");
            }
        }
        let HybridSignature([ed25519, ml_dsa_65]) = good;
        let swapped = HybridSignature([ml_dsa_65, ed25519]);
        assert_eq!(
            verifier.verify(domain, b"head", &swapped),
            Err(SignError::Refused)
        );
    }

    #[test]
    fn json_carries_the_algorithm_and_key_ids_and_only_the_exact_two_entries_parse() {
        let keys = Keys::new();
        let signature = keys.signer().sign(Domain::Release, b"{}").unwrap();
        let sent = serde_json::to_value(&signature).unwrap();
        assert_eq!(
            (&sent[0]["alg"], &sent[0]["key_id"]),
            (&json!("ed25519"), &json!("a"))
        );
        assert_eq!(
            (&sent[1]["alg"], &sent[1]["key_id"]),
            (&json!("ml-dsa-65"), &json!("b"))
        );
        let parse = |text: &str| serde_json::from_str::<HybridSignature>(text);
        assert_eq!(parse(&sent.to_string()).unwrap(), signature);

        let edit = |change: &dyn Fn(&mut Value)| {
            let mut value = sent.clone();
            change(&mut value);
            value.to_string()
        };
        let unpadded = sent[0]["bytes"].as_str().unwrap().trim_end_matches('=');
        for (text, why) in [
            (json!([sent[0]]).to_string(), "one entry"),
            (
                json!([sent[0], sent[1], sent[1]]).to_string(),
                "three entries",
            ),
            (
                edit(&|v| v[1]["alg"] = json!("ml-dsa-44")),
                "an unknown algorithm",
            ),
            (
                edit(&|v| v[0]["alg"] = json!({"ed25519": null})),
                "an algorithm as an object",
            ),
            (
                edit(&|v| v[0] = json!([v[0]["alg"], v[0]["key_id"], v[0]["bytes"]])),
                "an entry as a list",
            ),
            (edit(&|v| v[0]["note"] = json!("")), "an unknown field"),
            (
                edit(&|v| v[0]["bytes"] = json!(unpadded)),
                "base64 without padding",
            ),
            (
                sent.to_string()
                    .replacen("\"key_id\"", "\"key_id\":\"a\",\"key_id\"", 1),
                "a field twice",
            ),
        ] {
            assert!(parse(&text).is_err(), "{why}");
        }
    }

    #[test]
    fn a_key_of_another_algorithm_or_strength_is_refused() {
        let keys = Keys::new();
        let weak = PqdsaKeyPair::generate(&ML_DSA_44_SIGNING).unwrap();
        let ed25519 = keys.ed25519.to_pkcs8v1().unwrap();
        let ed25519 = key("a", ed25519.as_ref());
        let public = key("a", keys.ed25519.public_key().as_ref());
        for (private, shared) in [
            (
                weak.to_pkcs8v1().unwrap().as_ref(),
                weak.public_key().as_ref(),
            ),
            (ed25519.bytes, public.bytes),
        ] {
            let refused = Some(SignError::Key(Algorithm::MlDsa65));
            assert_eq!(Signer::new(ed25519, key("b", private)).err(), refused);
            assert_eq!(Verifier::new(public, key("b", shared)).err(), refused);
        }
    }
}
