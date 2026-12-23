// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The macOS app. Bundle it with `app/macos/bundle.sh`.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{px, size};
    use lina_ui::{LaunchOptions, conversation_argument, launch, synthetic::SyntheticSource};

    gpui_platform::application().run(|cx| {
        launch(
            cx,
            LaunchOptions {
                source: Box::new(SyntheticSource::default()),
                open: conversation_argument(),
                window_size: Some(size(px(1120.), px(760.))),
                font_family: None,
            },
        );
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {}
