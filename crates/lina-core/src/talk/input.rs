//! What the owner sends to a talk route, in one shape whatever the client: parts, each with the client that sent
//! them. An [`Input`] is built only here, so every input is validated, expanded and masked the same way before it is
//! stored or sent to a model.

use std::fmt::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::references::{self, Kind, Reference, Scope};
use crate::large_files::POINTER_LIMIT;
use crate::permissions::redact;

/// The text parts of a message together.
pub const MAX_CHARS: usize = 4000;
/// The images and files of a message together, as the client sent them (base64 text).
pub const MAX_BYTES: usize = 20 * 1024 * 1024;

/// The client that sent an input. It belongs to the sender, so the client names itself once per build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    Web,
    Desktop,
    Mobile,
    Glasses,
    Telegram,
}

impl Client {
    pub const ALL: [Client; 5] = [
        Self::Web,
        Self::Desktop,
        Self::Mobile,
        Self::Glasses,
        Self::Telegram,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
            Self::Glasses => "glasses",
            Self::Telegram => "telegram",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == name)
    }
}

/// One part as a client sends it. A file is inline for now: `data` holds its bytes in base64.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Sent {
    Text {
        text: String,
    },
    /// A data URL, `data:image/<type>;base64,<data>`.
    Image {
        url: String,
    },
    /// A picture of the client's screen, in the same data URL form.
    ScreenCapture {
        url: String,
    },
    File {
        name: String,
        media_type: String,
        data: String,
    },
    Reference {
        kind: Kind,
        target: String,
    },
}

/// Why an input was not taken.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Empty,
    TooLong,
    InvalidImage,
    TooLarge,
    ReferencesTooLarge { limit: usize },
    InvalidFile,
}

/// A validated, expanded and masked input. `words` is what the model reads, `images` are the data URLs of the image
/// and screen capture parts in order, and `parts` is what the row keeps of each part, without the image bytes.
#[derive(Clone)]
pub struct Input {
    client: Client,
    words: String,
    images: Vec<String>,
    parts: Vec<Value>,
}

impl Input {
    pub fn words(&self) -> &str {
        &self.words
    }

    pub fn images(&self) -> &[String] {
        &self.images
    }

    /// The native member of the row this input is stored in.
    pub fn native(&self) -> Value {
        json!({"input": {"client": self.client.as_str(), "parts": self.parts}})
    }

    /// `members`, the native members the row has already, with [`Self::native`] among them.
    pub fn with_native(&self, members: Option<Value>) -> Option<Value> {
        let mut native = self.native();
        if let Some(Value::Object(members)) = members {
            native
                .as_object_mut()
                .expect("native is an object")
                .extend(members);
        }
        Some(native)
    }

    /// One text, masked and otherwise as it is: the words the core writes for the owner, such as a to-do's answer.
    pub fn from_words(client: Client, text: &str) -> Self {
        Self {
            client,
            words: redact::stored(text),
            images: Vec::new(),
            parts: vec![json!({"type": "text"})],
        }
    }

    /// Validates `sent`, expands its references and files into the words, and masks the words once at the end.
    pub async fn take(client: Client, sent: Vec<Sent>, scope: &Scope<'_>) -> Result<Self, Refused> {
        let content = |part: &Sent| match part {
            Sent::Text { text } => !text.trim().is_empty(),
            _ => true,
        };
        if !sent.iter().any(content) {
            return Err(Refused::Empty);
        }
        let (mut typed, mut bytes) = (0, 0);
        for part in &sent {
            match part {
                Sent::Text { text } => typed += text.chars().count(),
                Sent::Image { url } | Sent::ScreenCapture { url } => bytes += url.len(),
                Sent::File { data, .. } => bytes += data.len(),
                Sent::Reference { .. } => {}
            }
        }
        if typed > MAX_CHARS {
            return Err(Refused::TooLong);
        }
        if bytes > MAX_BYTES {
            return Err(Refused::TooLarge);
        }
        let mut taken = Taken::default();
        for part in sent {
            taken.add(part)?;
        }
        let words = taken.words(scope).await?;
        Ok(Self {
            client,
            words: redact::stored(&words),
            images: taken.images,
            parts: taken.parts,
        })
    }
}

#[derive(Default)]
struct Taken {
    texts: Vec<String>,
    images: Vec<String>,
    refs: Vec<Reference>,
    /// Text files, as (name, text).
    read: Vec<(String, String)>,
    /// Other files, as (name, media type, bytes).
    named: Vec<(String, String, usize)>,
    parts: Vec<Value>,
}

impl Taken {
    fn add(&mut self, part: Sent) -> Result<(), Refused> {
        match part {
            Sent::Text { text } => {
                let text = text.trim();
                if text.is_empty() {
                    return Ok(());
                }
                self.parts.push(json!({"type": "text"}));
                // The reference syntax in a text is the same input as a reference part.
                for found in references::parse(text) {
                    self.keep_reference(&found);
                    self.refs.push(found);
                }
                self.texts.push(text.to_owned());
            }
            Sent::Image { url } => self.image("image", url)?,
            Sent::ScreenCapture { url } => self.image("screen_capture", url)?,
            Sent::File {
                name,
                media_type,
                data,
            } => self.file(&name, &media_type, &data)?,
            Sent::Reference { kind, target } => {
                let sent = Reference::sent(kind, &target);
                self.keep_reference(&sent);
                self.refs.push(sent);
            }
        }
        Ok(())
    }

    fn keep_reference(&mut self, reference: &Reference) {
        self.parts.push(json!({
            "type": "reference",
            "kind": reference.kind,
            "target": redact::stored(&reference.target),
        }));
    }

    fn image(&mut self, kind: &str, url: String) -> Result<(), Refused> {
        if !is_image(&url) {
            return Err(Refused::InvalidImage);
        }
        self.parts.push(json!({"type": kind}));
        self.images.push(url);
        Ok(())
    }

    fn file(&mut self, name: &str, media_type: &str, data: &str) -> Result<(), Refused> {
        let bytes = STANDARD.decode(data).map_err(|_| Refused::InvalidFile)?;
        if u64::try_from(bytes.len()).map_or(true, |n| n > POINTER_LIMIT) {
            return Err(Refused::InvalidFile);
        }
        // A NUL is no text: Postgres text columns reject it.
        let text = String::from_utf8(bytes.clone())
            .ok()
            .filter(|text| !text.contains('\0'));
        let kept = match &text {
            Some(text) => redact::stored(text).into_bytes(),
            None => bytes.clone(),
        };
        self.parts.push(json!({
            "type": "file",
            "name": redact::stored(name),
            "media_type": redact::stored(media_type),
            "size": kept.len(),
            "sha256": format!("{:x}", Sha256::digest(&kept)),
            "data": STANDARD.encode(&kept),
        }));
        match text {
            Some(text) => self.read.push((name.to_owned(), text)),
            None => self
                .named
                .push((name.to_owned(), media_type.to_owned(), bytes.len())),
        }
        Ok(())
    }

    /// The text parts, then the references and files, each section as `references` writes it.
    async fn words(&self, scope: &Scope<'_>) -> Result<String, Refused> {
        let files: Vec<(&str, &str)> = self
            .read
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let mut words = references::expand(&self.texts.join("\n\n"), &self.refs, &files, scope)
            .await
            .map_err(|too| Refused::ReferencesTooLarge { limit: too.limit })?;
        if !self.named.is_empty() {
            words.push_str("\n\n--- Attached files ---");
            for (name, media_type, size) in &self.named {
                let _ = write!(words, "\n- {name} ({media_type}, {size} bytes)");
            }
        }
        Ok(words)
    }
}

fn is_image(url: &str) -> bool {
    url.strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(";base64,"))
        .is_some_and(|(kind, data)| {
            !kind.is_empty() && !kind.contains([';', ',']) && !data.is_empty()
        })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    const PNG: &str = "data:image/png;base64,aGVsbG8=";

    async fn take(sent: Vec<Sent>) -> Result<Input, Refused> {
        let scope = Scope {
            home: Path::new("/"),
            workdir: None,
            window: 100_000,
        };
        Input::take(Client::Web, sent, &scope).await
    }

    fn text(text: &str) -> Sent {
        Sent::Text {
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_message_needs_a_part_with_content() {
        assert_eq!(take(vec![]).await.err(), Some(Refused::Empty));
        assert_eq!(take(vec![text("  \n")]).await.err(), Some(Refused::Empty));
        let picture = take(vec![text(" "), Sent::Image { url: PNG.into() }]).await;
        let picture = picture.expect("a picture with no text is a message");
        assert!(picture.words().is_empty() && picture.images() == [PNG]);
    }

    #[tokio::test]
    async fn parts_are_kept_in_the_order_they_were_sent() {
        let sent = vec![
            text("Look at @url:ftp://example.com/x"),
            Sent::ScreenCapture { url: PNG.into() },
            Sent::File {
                name: "bin".into(),
                media_type: "application/octet-stream".into(),
                data: STANDARD.encode([0xff, 0x00, 0x01]),
            },
            text("Then this."),
        ];
        let input = take(sent).await.unwrap();
        let native = input.native();
        let kinds: Vec<&str> = native["input"]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["text", "reference", "screen_capture", "file", "text"]
        );
        assert!(
            input
                .words()
                .starts_with("Look at @url:ftp://example.com/x\n\nThen this.")
        );
        assert!(
            input
                .words()
                .ends_with("--- Attached files ---\n- bin (application/octet-stream, 3 bytes)")
        );
    }

    #[tokio::test]
    async fn limits_name_their_own_refusal() {
        let long = "a".repeat(MAX_CHARS + 1);
        assert_eq!(take(vec![text(&long)]).await.err(), Some(Refused::TooLong));
        let bad = |url: &str| take(vec![Sent::Image { url: url.into() }]);
        assert_eq!(
            bad("https://example.com/dot.png").await.err(),
            Some(Refused::InvalidImage)
        );
        assert_eq!(
            bad("data:image/png;base64,").await.err(),
            Some(Refused::InvalidImage)
        );
        let file = |data: String| Sent::File {
            name: "f".into(),
            media_type: "x/y".into(),
            data,
        };
        assert_eq!(
            take(vec![file("not base64!".into())]).await.err(),
            Some(Refused::InvalidFile)
        );
        let over = STANDARD.encode(vec![b'x'; POINTER_LIMIT as usize + 1]);
        assert_eq!(
            take(vec![file(over)]).await.err(),
            Some(Refused::InvalidFile)
        );
    }
}
