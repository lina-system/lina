use std::iter;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

/// A message row's content and native column, for a tool result and an owner's message alike. One with images is
/// stored as its parts, the text then the images in order, with their summary as content, so no image data reaches the
/// search indexes; any other is its text alone.
pub fn with_images(text: String, images: Vec<String>) -> (String, Option<Value>) {
    if images.is_empty() {
        return (text, None);
    }
    let parts: Vec<Part> = iter::once(Part::Text { text })
        .chain(images.into_iter().map(|url| Part::ImageUrl {
            image_url: Image { url },
        }))
        .collect();
    (summary(&parts), Some(json!({ "parts": parts })))
}
