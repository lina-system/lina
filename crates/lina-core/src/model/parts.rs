use serde::{Deserialize, Serialize};

/// One content part of a message, in the chat-completions shape the store and the request share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    ImageUrl { image_url: Image },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// A data URL: `data:<mime type>;base64,<data>`.
    pub url: String,
}

/// The parts as text, for a model that takes no images: each text, and `[image]` for each image, one per line.
pub fn summary(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|part| match part {
            Part::Text { text } => text.as_str(),
            Part::ImageUrl { .. } => "[image]",
        })
        .collect::<Vec<_>>()
        .join("\n")
}
