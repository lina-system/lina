// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Colours and type, read from the design tokens the web app uses. The tokens hold a full light
//! palette and only overrides for dark, so the app draws the light one.

use gpui::{App, Global, Pixels, Rgba, px};
use serde::{Deserialize, Deserializer, de::Error};

/// Below this width the window shows one column and uses the phone type scale.
pub const TWO_COLUMNS_FROM: Pixels = px(760.);
/// The widest a message column gets (docs/design/chat.md).
pub const COLUMN_MAX: Pixels = px(760.);
pub const RADIUS_CARD: Pixels = px(20.);
pub const RADIUS_BUBBLE: Pixels = px(14.);
pub const TOUCH: Pixels = px(44.);

#[derive(Deserialize)]
pub struct Theme {
    #[serde(rename = "light")]
    pub color: Palette,
    #[serde(rename = "type")]
    scales: Scales,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Palette {
    pub text: Rgba,
    pub muted: Rgba,
    pub canvas: Rgba,
    pub talk_ground: Rgba,
    pub talk_bubble: Rgba,
    pub talk_raised: Rgba,
    pub divider: Rgba,
    pub flat_select: Rgba,
    pub hover_bg: Rgba,
    pub accent: Rgba,
    pub accent_fill: Rgba,
    pub on_accent: Rgba,
    pub accent_soft: Rgba,
    pub error_text: Rgba,
    pub placeholder: Rgba,
    pub field_line: Rgba,
}

#[derive(Deserialize)]
struct Scales {
    desktop: Scale,
    phone: Scale,
}

#[derive(Deserialize)]
pub struct Scale {
    pub meta: TextStep,
    pub sub: TextStep,
    pub label: TextStep,
    pub body: TextStep,
    pub title: TextStep,
}

#[derive(Clone, Copy, Deserialize)]
pub struct TextStep {
    #[serde(deserialize_with = "pixels")]
    pub size: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub line: Pixels,
}

fn pixels<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Pixels, D::Error> {
    let value = String::deserialize(deserializer)?;
    Pixels::try_from(value.as_str()).map_err(D::Error::custom)
}

impl Global for Theme {}

impl Theme {
    pub fn from_tokens() -> Self {
        serde_json::from_str(include_str!("../../../../docs/design/tokens.json"))
            .expect("the design tokens hold every colour and size the app uses")
    }

    pub fn of(cx: &App) -> &Self {
        cx.global()
    }

    pub fn scale(&self, narrow: bool) -> &Scale {
        if narrow {
            &self.scales.phone
        } else {
            &self.scales.desktop
        }
    }
}
