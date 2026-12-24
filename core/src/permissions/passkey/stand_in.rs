//! A passkey for tests: an ES256 key made at run time that answers as a browser and its authenticator do. A test
//! changes a public field to get an answer that must be refused.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::SecretKey;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{ATTESTED, COSE_X, COSE_Y, PRESENT_AND_VERIFIED, Site};

#[derive(Clone)]
pub struct StandIn {
    key: SecretKey,
    pub id: Vec<u8>,
    pub origin: String,
    pub rp_id: String,
    pub cross_origin: bool,
    pub flags: u8,
    pub count: u32,
    /// The `type` of the client data when it registers and when it signs.
    pub create: &'static str,
    pub get: &'static str,
}

impl StandIn {
    pub fn new(origin: &str) -> Self {
        let mut id = vec![0; 16];
        getrandom::fill(&mut id).expect("the system random source");
        Self {
            key: SecretKey::generate(),
            id,
            origin: origin.to_owned(),
            rp_id: Site::parse(origin).expect("an origin").rp_id,
            cross_origin: false,
            flags: PRESENT_AND_VERIFIED,
            count: 0,
            create: "webauthn.create",
            get: "webauthn.get",
        }
    }

    pub fn credential(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.id)
    }

    fn client_data(&self, kind: &str, challenge: &str) -> Vec<u8> {
        json!({"type": kind, "challenge": challenge, "origin": self.origin, "crossOrigin": self.cross_origin})
            .to_string()
            .into_bytes()
    }

    fn head(&self, flags: u8) -> Vec<u8> {
        let rp = Sha256::digest(self.rp_id.as_bytes());
        [&rp[..], &[flags], &self.count.to_be_bytes()].concat()
    }

    /// The answer to `navigator.credentials.create`.
    pub fn create(&self, challenge: &str) -> Value {
        let point = self.key.public_key().to_sec1_point(false);
        let (x, y) = point.as_bytes()[1..].split_at(32);
        let length = u16::try_from(self.id.len()).expect("a short credential ID");
        let data = [
            &self.head(self.flags | ATTESTED)[..],
            &[0; 16],
            &length.to_be_bytes(),
            &self.id,
            COSE_X,
            x,
            COSE_Y,
            y,
        ]
        .concat();
        json!({
            "authenticator_data": URL_SAFE_NO_PAD.encode(data),
            "client_data": URL_SAFE_NO_PAD.encode(self.client_data(self.create, challenge)),
        })
    }

    /// The answer to `navigator.credentials.get`.
    pub fn sign(&self, challenge: &str) -> Value {
        let data = self.head(self.flags);
        let client_data = self.client_data(self.get, challenge);
        let message = [&data[..], &Sha256::digest(&client_data)[..]].concat();
        let signature: Signature = SigningKey::from(&self.key).sign(&message);
        json!({
            "credential_id": self.credential(),
            "authenticator_data": URL_SAFE_NO_PAD.encode(data),
            "client_data": URL_SAFE_NO_PAD.encode(client_data),
            "signature": URL_SAFE_NO_PAD.encode(signature.to_der().as_bytes()),
        })
    }
}
