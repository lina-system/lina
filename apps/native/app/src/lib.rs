// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The screens of the native apps, drawn with GPUI. The entry points in `entry/` differ only in how
//! a platform starts; everything drawn is here.

mod draft;
mod field;
#[cfg(not(target_family = "wasm"))]
pub mod live;
mod root;
pub mod source;
#[cfg(not(target_family = "wasm"))]
pub mod startup;
pub mod synthetic;
mod theme;
mod thread;
mod transcript;

use gpui::{
    App, KeyBinding, Menu, MenuItem, Pixels, SharedString, Size, TitlebarOptions, WindowBounds, WindowOptions, actions,
    prelude::*, px, size,
};

use crate::{
    root::Root,
    source::{ConversationId, ConversationSource, Feed},
    theme::Theme,
};

pub struct LaunchOptions {
    pub source: Box<dyn ConversationSource>,
    /// The conversation to start in.
    pub open: Option<ConversationId>,
    /// `None` where the platform decides: a phone, or a browser page.
    pub window_size: Option<Size<Pixels>>,
    /// `None` uses the system font. A browser page has none and must name one it loaded.
    pub font_family: Option<SharedString>,
}

/// The id after `--conversation` on the command line.
pub fn conversation_argument() -> Option<ConversationId> {
    let mut arguments = std::env::args().skip_while(|argument| argument != "--conversation");
    arguments.nth(1).map(|id| ConversationId(id.into()))
}

actions!(lina, [Quit]);

pub fn launch(cx: &mut App, options: LaunchOptions) {
    cx.set_global(Theme::from_tokens());
    field::bind_keys(cx);
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.set_menus([Menu::new("LINA").items([MenuItem::action("LINA 종료", Quit)])]);
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();

    let window_bounds = options
        .window_size
        .map(|window_size| WindowBounds::centered(None, window_size, cx));
    let window_options = WindowOptions {
        window_bounds,
        window_min_size: Some(size(px(360.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("LINA".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.open_window(window_options, |_, cx| {
        let feed = cx.new(|cx| Feed::new(options.source, cx));
        cx.new(|cx| Root::new(feed, options.open, options.font_family, cx))
    })
    .detach_and_log_err(cx);
}
