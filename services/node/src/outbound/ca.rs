//! Ephemeral per-run X.509 v3 CA and per-host leaf certificate minting (lina#619).
//!
//! The CA private key stays in memory for the life of one run. Only the public CA certificate PEM
//! is written to `runs/<run>/outbound-ca.pem`, which is reclaimed with `RunTemp`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Duration, Utc};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use sha2::{Digest as _, Sha256};

const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const OID_SUBJECT_KEY_ID: &[u8] = &[0x55, 0x1d, 0x0e];
const OID_AUTHORITY_KEY_ID: &[u8] = &[0x55, 0x1d, 0x23];

/// Ephemeral per-run CA that mints and caches leaf certificates for intercepted HTTPS hosts.
pub struct OutboundCa {
    ca_key: SigningKey,
    ca_der: Vec<u8>,
    ca_pem: String,
    ca_ski: [u8; 20],
    leaf_key_der: Vec<u8>,
    leaf_spki: Vec<u8>,
    cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl OutboundCa {
    pub fn generate() -> Self {
        Self::with_keys(random_signing_key(), random_signing_key())
    }

    fn with_keys(ca_key: SigningKey, leaf_key: SigningKey) -> Self {
        let ca_pub = uncompressed_point(&ca_key);
        let ca_spki = encode_spki(&ca_pub);
        let ca_ski = key_id(&ca_pub);

        let ca_der = sign_cert(
            &ca_key,
            "LINA Outbound Gate",
            "LINA Outbound Gate",
            &ca_spki,
            &[
                extension(
                    OID_BASIC_CONSTRAINTS,
                    true,
                    &der_seq(&[der_bool(true), der_uint_u64(0)]),
                ),
                extension(OID_KEY_USAGE, true, &der_bit_string(&[0x06], 1)),
                extension(OID_SUBJECT_KEY_ID, false, &der_octet_string(&ca_ski)),
            ],
        );
        let ca_pem = to_pem(&ca_der);

        let leaf_pub = uncompressed_point(&leaf_key);
        let leaf_spki = encode_spki(&leaf_pub);
        let leaf_key_der = encode_pkcs8(&leaf_key, &leaf_pub);

        Self {
            ca_key,
            ca_der,
            ca_pem,
            ca_ski,
            leaf_key_der,
            leaf_spki,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn ca_pem(&self) -> &str {
        &self.ca_pem
    }

    #[cfg(test)]
    pub fn ca_der(&self) -> &[u8] {
        &self.ca_der
    }

    /// Returns a cached or freshly minted leaf certificate for `host` (DNS name or IP literal).
    pub fn leaf_for(&self, host: &str) -> Arc<CertifiedKey> {
        let key = host.to_ascii_lowercase();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = cache.get(&key) {
            return Arc::clone(existing);
        }
        let san = match key.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => der_seq(&[der_tlv(0x87, &ip.octets())]),
            Ok(IpAddr::V6(ip)) => der_seq(&[der_tlv(0x87, &ip.octets())]),
            Err(_) => der_seq(&[der_tlv(0x82, key.as_bytes())]),
        };
        let aki = der_seq(&[der_tlv(0x80, &self.ca_ski)]);
        let eku = der_seq(&[der_oid(OID_SERVER_AUTH)]);
        let leaf_der = sign_cert(
            &self.ca_key,
            "LINA Outbound Gate",
            &key,
            &self.leaf_spki,
            &[
                extension(OID_BASIC_CONSTRAINTS, true, &der_seq(&[])),
                extension(OID_KEY_USAGE, true, &der_bit_string(&[0x80], 7)),
                extension(OID_EXT_KEY_USAGE, false, &eku),
                extension(OID_SUBJECT_ALT_NAME, false, &san),
                extension(OID_AUTHORITY_KEY_ID, false, &aki),
            ],
        );
        let signing_key = rustls::crypto::aws_lc_rs::sign::any_ecdsa_type(&PrivateKeyDer::Pkcs8(
            PrivatePkcs8KeyDer::from(self.leaf_key_der.clone()),
        ))
        .expect("generated P-256 PKCS#8 key is valid");
        let chain = vec![
            CertificateDer::from(leaf_der),
            CertificateDer::from(self.ca_der.clone()),
        ];
        let certified = Arc::new(CertifiedKey::new(chain, signing_key));
        cache.insert(key, Arc::clone(&certified));
        certified
    }
}

fn random_signing_key() -> SigningKey {
    let mut bytes = [0u8; 32];
    loop {
        getrandom::fill(&mut bytes).expect("OS randomness is available");
        if let Ok(key) = SigningKey::from_bytes(&bytes.into()) {
            return key;
        }
    }
}

fn random_serial() -> Vec<u8> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS randomness is available");
    bytes[0] &= 0x7f;
    bytes[0] |= 0x01;
    der_integer(&bytes)
}

fn uncompressed_point(key: &SigningKey) -> Vec<u8> {
    key.verifying_key().to_sec1_point(false).as_bytes().to_vec()
}

fn key_id(pub_point: &[u8]) -> [u8; 20] {
    let digest = Sha256::digest(pub_point);
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest[..20]);
    out
}

fn encode_spki(pub_point: &[u8]) -> Vec<u8> {
    let alg = der_seq(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]);
    der_seq(&[alg, der_bit_string(pub_point, 0)])
}

fn encode_pkcs8(key: &SigningKey, pub_point: &[u8]) -> Vec<u8> {
    let scalar = key.to_bytes();
    let ec_priv = der_seq(&[
        der_uint_u64(1),
        der_octet_string(&scalar),
        der_tlv(0xa1, &der_bit_string(pub_point, 0)),
    ]);
    let alg = der_seq(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]);
    der_seq(&[der_uint_u64(0), alg, der_octet_string(&ec_priv)])
}

fn sign_cert(
    issuer_key: &SigningKey,
    issuer_cn: &str,
    subject_cn: &str,
    subject_spki: &[u8],
    extensions: &[Vec<u8>],
) -> Vec<u8> {
    let now = DateTime::<Utc>::from(SystemTime::now());
    let not_before = (now - Duration::hours(1))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let not_after = (now + Duration::hours(24))
        .format("%y%m%d%H%M%SZ")
        .to_string();
    let sig_alg = der_seq(&[der_oid(OID_ECDSA_SHA256)]);
    let validity = der_seq(&[
        der_tlv(0x17, not_before.as_bytes()),
        der_tlv(0x17, not_after.as_bytes()),
    ]);
    let ext_seq = der_seq(extensions);
    let tbs = der_seq(&[
        der_tlv(0xa0, &der_uint_u64(2)),
        random_serial(),
        sig_alg.clone(),
        encode_name(issuer_cn),
        validity,
        encode_name(subject_cn),
        subject_spki.to_vec(),
        der_tlv(0xa3, &ext_seq),
    ]);
    let sig: Signature = issuer_key.sign(&tbs);
    let sig_der = sig.to_der();
    der_seq(&[tbs, sig_alg, der_bit_string(sig_der.as_bytes(), 0)])
}

fn encode_name(cn: &str) -> Vec<u8> {
    let atv = der_seq(&[der_oid(OID_COMMON_NAME), der_tlv(0x0c, cn.as_bytes())]);
    let rdn = der_tlv(0x31, &atv);
    der_seq(&[rdn])
}

fn extension(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let mut parts = vec![der_oid(oid)];
    if critical {
        parts.push(der_bool(true));
    }
    parts.push(der_octet_string(value));
    der_seq(&parts)
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 5);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_seq(items: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = items.iter().map(Vec::len).sum();
    let mut body = Vec::with_capacity(total);
    for item in items {
        body.extend_from_slice(item);
    }
    der_tlv(0x30, &body)
}

fn der_bool(val: bool) -> Vec<u8> {
    der_tlv(0x01, &[if val { 0xff } else { 0x00 }])
}

fn der_uint_u64(val: u64) -> Vec<u8> {
    if val == 0 {
        return der_tlv(0x02, &[0]);
    }
    let raw = val.to_be_bytes();
    let first = raw.iter().position(|&b| b != 0).unwrap_or(raw.len() - 1);
    der_integer(&raw[first..])
}

fn der_integer(bytes: &[u8]) -> Vec<u8> {
    let trimmed = bytes
        .iter()
        .position(|&b| b != 0)
        .map_or(&[0u8][..], |i| &bytes[i..]);
    if trimmed[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(trimmed.len() + 1);
        padded.push(0);
        padded.extend_from_slice(trimmed);
        der_tlv(0x02, &padded)
    } else {
        der_tlv(0x02, trimmed)
    }
}

fn der_oid(oid: &[u8]) -> Vec<u8> {
    der_tlv(0x06, oid)
}

fn der_octet_string(bytes: &[u8]) -> Vec<u8> {
    der_tlv(0x04, bytes)
}

fn der_bit_string(bytes: &[u8], unused_bits: u8) -> Vec<u8> {
    let mut content = Vec::with_capacity(bytes.len() + 1);
    content.push(unused_bits);
    content.extend_from_slice(bytes);
    der_tlv(0x03, &content)
}

fn to_pem(der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, RootCertStore, ServerConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn minted_leaf_cert_verifies_against_ephemeral_ca_for_dns_and_ip() {
        let ca = OutboundCa::generate();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(ca.ca_der().to_vec()))
            .unwrap();
        let client_cfg = Arc::new(
            ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );

        for host in ["api.example.com", "127.0.0.1"] {
            let leaf = ca.leaf_for(host);
            let server_cfg = Arc::new(
                ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::aws_lc_rs::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(SingleCert(leaf))),
            );
            let (client_io, server_io) = tokio::io::duplex(4096);
            let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
            let connector = tokio_rustls::TlsConnector::from(Arc::clone(&client_cfg));
            let sni = ServerName::try_from(host.to_owned()).unwrap();

            let server = tokio::spawn(async move {
                let mut tls = acceptor.accept(server_io).await.unwrap();
                let mut buf = [0u8; 4];
                tls.read_exact(&mut buf).await.unwrap();
                tls.write_all(&buf).await.unwrap();
            });
            let mut client = connector.connect(sni, client_io).await.unwrap();
            client.write_all(b"ping").await.unwrap();
            let mut reply = [0u8; 4];
            client.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"ping");
            server.await.unwrap();
        }
    }

    #[test]
    fn the_tls_provider_keeps_the_leaf_key_fingerprint() {
        let key = |byte: u8| SigningKey::from_bytes(&[byte; 32].into()).unwrap();
        let leaf = OutboundCa::with_keys(key(1), key(2)).leaf_for("api.example.com");
        leaf.keys_match().unwrap();
        // SHA-256 of the public key `openssl ec -pubout -outform DER` writes for the same private key.
        assert_eq!(
            base16ct::lower::encode_string(&Sha256::digest(leaf.key.public_key().unwrap())),
            "5a07a723c7956830ae2e6be0ef71b3991162f5ea42d2d54b869cf216734d78d3"
        );
    }

    #[derive(Debug)]
    struct SingleCert(Arc<CertifiedKey>);

    impl rustls::server::ResolvesServerCert for SingleCert {
        fn resolve(
            &self,
            _client_hello: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<CertifiedKey>> {
            Some(Arc::clone(&self.0))
        }
    }
}
