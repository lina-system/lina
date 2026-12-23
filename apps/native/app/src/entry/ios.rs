// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The iPhone app. Build and start it in a simulator with `app/ios/build-sim.sh` and `run-sim.sh`.

#[cfg(target_os = "ios")]
fn main() {
    use lina_ui::{LaunchOptions, conversation_argument, launch, synthetic::SyntheticSource};

    gpui_platform::application().run(|cx| {
        launch(
            cx,
            LaunchOptions {
                source: Box::new(SyntheticSource::default()),
                open: conversation_argument(),
                window_size: None,
                font_family: None,
            },
        );
    });
}

#[cfg(not(target_os = "ios"))]
fn main() {}
