// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! TLS with the certificate for `localhost` ([how it was made](tls/README.md)).

use std::net::TcpStream;
use std::sync::Arc;

use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::server::Stream;

pub const CA: &[u8] = include_bytes!("tls/ca.der");

pub fn encrypt(stream: TcpStream) -> Box<dyn Stream> {
    let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(
                include_bytes!("tls/localhost.der").as_slice(),
            )],
            PrivatePkcs8KeyDer::from(include_bytes!("tls/localhost.key.der").as_slice()).into(),
        )
        .unwrap();
    let tls = ServerConnection::new(Arc::new(config)).unwrap();
    Box::new(StreamOwned::new(tls, stream))
}
