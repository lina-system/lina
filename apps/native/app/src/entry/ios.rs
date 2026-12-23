// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The iPhone app. Build and start it in a simulator with `app/ios/build-sim.sh` and `run-sim.sh`.

#[cfg(target_os = "ios")]
fn main() {
    use lina_native_client::ClientName;
    use lina_ui::{LaunchOptions, conversation_argument, launch, startup::source_from_environment};

    gpui_platform::application().run(|cx| {
        launch(
            cx,
            LaunchOptions {
                source: source_from_environment(ClientName::Mobile),
                open: conversation_argument(),
                window_size: None,
                font_family: None,
            },
        );
    });
}

#[cfg(not(target_os = "ios"))]
fn main() {}
