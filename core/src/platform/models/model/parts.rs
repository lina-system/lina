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

const IMAGE: &str = "[image]";

/// The parts as text, for a model that takes no images: each text, and `[image]` for each image, one per line.
pub fn summary(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|part| match part {
            Part::Text { text } => text.as_str(),
            Part::ImageUrl { .. } => IMAGE,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of a message [`with_images`] stored with `images` images: its content without their lines.
pub fn text(content: &str, images: usize) -> &str {
    content
        .strip_suffix(image_lines(images).as_str())
        .unwrap_or(content)
}

/// What [`with_images`] writes after the text for `images` images.
pub fn image_lines(images: usize) -> String {
    format!("\n{IMAGE}").repeat(images)
}

/// A message row's content and native column: image parts plus `[image]` summary, or text alone.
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
