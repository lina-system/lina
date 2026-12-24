//! The one way to make an HTTP client. reqwest is built without a TLS provider and panics when none is installed, so
//! both constructors install aws-lc-rs first (lina#1992). `clippy.toml` refuses reqwest's named
//! constructors, but not `Client::default()` or `ClientBuilder::default()`, which panic the same way.

use std::sync::Once;

use reqwest::{Client, ClientBuilder};

pub fn new() -> Client {
    builder().build().expect("the default HTTP client builds")
}

#[allow(
    clippy::disallowed_methods,
    reason = "the provider is installed on the line above"
)]
pub fn builder() -> ClientBuilder {
    static PROVIDER: Once = Once::new();
    PROVIDER.call_once(|| {
        rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .expect("nothing else installs a TLS provider");
    });
    Client::builder()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;

    const X25519_MLKEM768: u16 = 0x11ec;
    const SUPPORTED_GROUPS: u16 = 10;
    const KEY_SHARE: u16 = 51;

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([bytes[at], bytes[at + 1]])
    }

    /// The body of one extension of a ClientHello handshake message (RFC 8446, section 4.1.2).
    fn extension(hello: &[u8], wanted: u16) -> &[u8] {
        assert_eq!(hello[0], 1, "not a ClientHello");
        let mut at = 4 + 2 + 32;
        at += 1 + usize::from(hello[at]);
        at += 2 + usize::from(u16_at(hello, at));
        at += 1 + usize::from(hello[at]);
        at += 2;
        while at < hello.len() {
            let body = at + 4;
            let end = body + usize::from(u16_at(hello, at + 2));
            if u16_at(hello, at) == wanted {
                return &hello[body..end];
            }
            at = end;
        }
        panic!("the ClientHello has no extension {wanted}");
    }

    fn key_share_groups(share: &[u8]) -> Vec<u16> {
        let mut groups = Vec::new();
        let mut at = 2;
        while at < share.len() {
            groups.push(u16_at(share, at));
            at += 4 + usize::from(u16_at(share, at + 2));
        }
        groups
    }

    #[tokio::test]
    async fn the_client_hello_offers_the_hybrid_group_first_with_its_key_share() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        let http = super::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();

        let read_hello = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut record = [0u8; 5];
            tcp.read_exact(&mut record).await.unwrap();
            assert_eq!(record[0], 22, "not a TLS handshake record");
            let mut hello = vec![0u8; usize::from(u16_at(&record, 3))];
            tcp.read_exact(&mut hello).await.unwrap();
            hello
        };
        let (hello, answer) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(read_hello, http.get(url).send())
        })
        .await
        .unwrap();
        assert!(answer.is_err(), "the listener never answers the handshake");

        let first_group = u16_at(extension(&hello, SUPPORTED_GROUPS), 2);
        let shares = key_share_groups(extension(&hello, KEY_SHARE));
        assert_eq!(
            first_group, X25519_MLKEM768,
            "first supported group: {first_group:#06x}"
        );
        assert!(
            shares.contains(&X25519_MLKEM768),
            "key shares: {shares:#06x?}"
        );
    }
}
