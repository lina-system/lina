// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The web page. Build it with `app/web/build.sh`, which names the font to put into it: a page cannot
//! read the system's fonts, and GPUI bundles none.

#[cfg(target_family = "wasm")]
fn main() {
    use std::borrow::Cow;

    use lina_ui::{LaunchOptions, launch, synthetic::SyntheticSource};

    const FONT: &[u8] = include_bytes!(env!("LINA_WEB_FONT"));

    gpui_platform::web_init();
    gpui_platform::single_threaded_web().run(|cx| {
        cx.text_system()
            .add_fonts(vec![Cow::Borrowed(FONT)])
            .expect("the bundled font loads");
        launch(
            cx,
            LaunchOptions {
                source: Box::new(SyntheticSource::default()),
                open: None,
                window_size: None,
                font_family: Some(env!("LINA_WEB_FONT_FAMILY").into()),
            },
        );
    });
}

#[cfg(not(target_family = "wasm"))]
fn main() {}
