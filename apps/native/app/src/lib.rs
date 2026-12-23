// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The screens of the native apps, drawn with GPUI. The entry points in `entry/` differ only in how
//! a platform starts; everything drawn is here.

mod draft;
mod field;
#[cfg(not(target_family = "wasm"))]
pub mod live;
mod outbox;
mod root;
pub mod source;
#[cfg(not(target_family = "wasm"))]
pub mod startup;
pub mod synthetic;
mod theme;
mod thread;
mod transcript;

use std::time::Duration;

use futures::future::{Either, select};
use gpui::{
    App, Entity, KeyBinding, Menu, MenuItem, Pixels, SharedString, Size, Task, TitlebarOptions, WindowBounds,
    WindowOptions, actions, prelude::*, px, size,
};

use crate::{
    root::Root,
    source::{ConversationId, ConversationSource, Feed},
    theme::Theme,
};

/// The longest a message on its way holds up quitting.
const LAST_ANSWER: Duration = Duration::from_secs(5);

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
    // Outlives the window, and the messages on their way with it.
    let feed = cx.new(|cx| Feed::new(options.source, cx));
    cx.on_action({
        let feed = feed.clone();
        move |_: &Quit, cx| {
            // Later, because the window that passes this on cannot be closed meanwhile.
            let feed = feed.clone();
            cx.defer(move |cx| close(&feed, cx));
        }
    });
    cx.set_menus([Menu::new("LINA").items([MenuItem::action("LINA 종료", Quit)])]);
    cx.on_window_closed({
        let feed = feed.clone();
        move |cx, _| {
            if cx.windows().is_empty() {
                quit(&feed, cx);
            }
        }
    })
    .detach();
    // When the system ends the app, GPUI gives this a moment only.
    cx.on_app_quit({
        let feed = feed.clone();
        move |cx| feed.read(cx).all_sent()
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
        cx.new(|cx| Root::new(feed, options.open, options.font_family, cx))
    })
    .detach_and_log_err(cx);
}

/// Closes the windows, so nothing new is written while the last message goes out. The app quits after the last one.
fn close(feed: &Entity<Feed>, cx: &mut App) {
    let windows = cx.windows();
    if windows.is_empty() {
        quit(feed, cx);
    }
    for window in windows {
        // An error means that it is closed already.
        window.update(cx, |_, window, _| window.remove_window()).ok();
    }
}

fn quit(feed: &Entity<Feed>, cx: &mut App) {
    let sent = all_sent(feed, cx);
    cx.spawn(async move |cx| {
        sent.await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// Ends once no message is on its way, or after [`LAST_ANSWER`]. The core drops a message whose sender is gone before
/// it was stored.
fn all_sent(feed: &Entity<Feed>, cx: &App) -> Task<()> {
    let sent = feed.read(cx).all_sent();
    let limit = cx.background_executor().timer(LAST_ANSWER);
    cx.foreground_executor().spawn(async move {
        match select(sent, limit).await {
            Either::Left(_) | Either::Right(_) => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::TestAppContext;

    use super::*;
    use crate::{source::Taken, synthetic::SyntheticSource};

    #[gpui::test]
    fn quitting_takes_no_new_input_while_a_message_is_on_its_way(cx: &mut TestAppContext) {
        let source = SyntheticSource::default();
        source.hold_posts();
        let options = LaunchOptions {
            source: Box::new(source.clone()),
            open: None,
            window_size: None,
            font_family: None,
        };
        cx.update(|cx| launch(cx, options));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        let _answer = (source.compose(&ConversationId("garden".into()), "goodbye".into()).post)();
        cx.update(|cx| cx.dispatch_action(&Quit));
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }

    #[gpui::test]
    fn quitting_waits_for_a_message_on_its_way_but_not_for_long(cx: &mut TestAppContext) {
        let source = SyntheticSource::default();
        source.hold_posts();
        let feed = cx.new(|cx| Feed::new(Box::new(source.clone()), cx));
        let start_to_quit = |cx: &mut TestAppContext| {
            let ready = Rc::new(Cell::new(false));
            let sent = cx.update(|cx| all_sent(&feed, cx));
            let told = Rc::clone(&ready);
            cx.foreground_executor
                .spawn(async move {
                    sent.await;
                    told.set(true);
                })
                .detach();
            cx.run_until_parked();
            ready
        };
        assert!(start_to_quit(cx).get(), "nothing is on its way");

        let message = source.compose(&ConversationId("garden".into()), "goodbye".into());
        let _answer = (message.post)();
        let ready = start_to_quit(cx);
        assert!(!ready.get());
        source
            .take_posted()
            .pop()
            .unwrap()
            .answer
            .send(Ok(Taken::InHistory))
            .unwrap();
        cx.run_until_parked();
        assert!(ready.get());

        let _never_answered = (message.post)();
        let ready = start_to_quit(cx);
        assert!(!ready.get());
        cx.executor().advance_clock(LAST_ANSWER);
        cx.run_until_parked();
        assert!(ready.get());
    }
}
