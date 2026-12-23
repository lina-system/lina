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
