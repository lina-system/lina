// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Which core to talk to, and as whom.

use std::fmt;

use reqwest::Url;
use reqwest::header::HeaderValue;
use serde::Deserialize;

/// The address of a core, such as `https://lina.example`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerUrl(Url);

/// The text is not the address of a core.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a core's address is http:// or https:// and a host, without a user name")]
pub struct InvalidServerUrl;

impl ServerUrl {
    /// Reads an address. A path, query or fragment is dropped, since the core serves at the root.
    ///
    /// # Errors
    /// [`InvalidServerUrl`] when it is not an `http` or `https` address, or holds a user name or password.
    pub fn parse(text: &str) -> Result<Self, InvalidServerUrl> {
        let mut url = Url::parse(text.trim()).map_err(|_| InvalidServerUrl)?;
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
            return Err(InvalidServerUrl);
        }
        url.set_path("");
        url.set_query(None);
        url.set_fragment(None);
        Ok(Self(url))
    }

    /// The address as text.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// `/api/lina/` and `segments`, each escaped.
    pub(crate) fn path(&self, segments: &[&str]) -> Url {
        let mut url = self.0.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.clear().extend(["api", "lina"]).extend(segments);
        }
        url
    }
}

/// The name this app gives itself in `X-Lina-Client`, one per build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientName {
    /// The app on a Mac or a PC.
    Desktop,
    /// The app on a phone.
    Mobile,
}

impl ClientName {
    pub(crate) fn header(self) -> HeaderValue {
        HeaderValue::from_static(match self {
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
        })
    }
}

/// The secret a paired device shows the core. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Token(HeaderValue);

/// The text cannot be a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a token is visible ASCII text")]
pub struct InvalidToken;

impl Token {
    /// Takes a token the app kept.
    ///
    /// # Errors
    /// [`InvalidToken`] when it is empty or cannot be sent in a header.
    pub fn new(text: &str) -> Result<Self, InvalidToken> {
        let mut value = HeaderValue::from_str(text).map_err(|_| InvalidToken)?;
        if value.to_str().map_err(|_| InvalidToken)?.is_empty() {
            return Err(InvalidToken);
        }
        value.set_sensitive(true);
        Ok(Self(value))
    }

    /// The secret itself, to keep in the system's key store.
    pub fn expose(&self) -> &str {
        self.0.to_str().unwrap_or_default()
    }

    pub(crate) fn header(&self) -> HeaderValue {
        self.0.clone()
    }
}

impl TryFrom<String> for Token {
    type Error = InvalidToken;

    fn try_from(text: String) -> Result<Self, InvalidToken> {
        Self::new(&text)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(hidden)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_cannot_leave_its_path_segment() {
        let server = ServerUrl::parse("https://lina.example/app/?x=1#y").unwrap();
        assert_eq!(server.as_str(), "https://lina.example/");
        let url = server.path(&["agents", "a/b?c#d", "talk"]);
        assert_eq!(url.as_str(), "https://lina.example/api/lina/agents/a%2Fb%3Fc%23d/talk");
    }

    #[test]
    fn an_address_that_is_not_a_plain_core_address_is_refused() {
        for text in [
            "lina.example",
            "ftp://lina.example",
            "https://user:secret@lina.example",
            "https://",
        ] {
            assert_eq!(ServerUrl::parse(text), Err(InvalidServerUrl), "{text}");
        }
    }

    #[test]
    fn a_token_is_not_printed() {
        let token = Token::new("s3cret").unwrap();
        assert!(!format!("{token:?}").contains("s3cret"));
        assert_eq!(token.expose(), "s3cret");
        assert_eq!(Token::new(""), Err(InvalidToken));
        assert_eq!(Token::new("two\nlines"), Err(InvalidToken));
    }
}
