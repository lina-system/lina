// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The window: the conversation list beside one conversation, or one of them at a time when narrow.

use std::collections::HashMap;

use gpui::{Context, Entity, FontWeight, Role, SharedString, Subscription, Window, div, prelude::*, px};

use crate::{
    source::{Conversation, ConversationId, Feed},
    theme::{TOUCH, TWO_COLUMNS_FROM, Theme},
    thread::Thread,
};

pub struct Root {
    feed: Entity<Feed>,
    /// What the owner opened. Without it a narrow window shows the list, a wide one the last
    /// shown or else the first conversation.
    open: Option<ConversationId>,
    /// What was shown last. A wide window stays on it, also when a new agent becomes the first.
    last_shown: Option<ConversationId>,
    /// Each keeps its draft, its reading position and its sent messages, also while its agent is not in the list.
    threads: HashMap<ConversationId, Entity<Thread>>,
    font_family: Option<SharedString>,
    _feed_changes: Subscription,
}

impl Root {
    pub fn new(
        feed: Entity<Feed>,
        open: Option<ConversationId>,
        font_family: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let _feed_changes = cx.observe(&feed, |this, feed, cx| {
            if feed.read(cx).removed() {
                this.threads.clear();
            }
            cx.notify();
        });
        // Opening another one would drop what was kept of it.
        let last_shown = feed.read(cx).opened();
        Self {
            feed,
            open,
            last_shown,
            threads: HashMap::new(),
            font_family,
            _feed_changes,
        }
    }

    fn thread(&mut self, conversation: &Conversation, window: &Window, cx: &mut Context<Self>) -> Entity<Thread> {
        let feed = &self.feed;
        self.threads
            .entry(conversation.id.clone())
            .or_insert_with(|| cx.new(|cx| Thread::new(conversation, feed.clone(), window, cx)))
            .clone()
    }

    fn select(&mut self, conversation: &Conversation, window: &mut Window, cx: &mut Context<Self>) {
        self.open = Some(conversation.id.clone());
        // On a phone the focus would raise the keyboard over the messages.
        if !is_narrow(window) {
            let thread = self.thread(conversation, window, cx);
            thread.update(cx, |thread, cx| thread.focus_field(window, cx));
        }
        cx.notify();
    }

    fn conversation_list(
        &self,
        conversations: Vec<Conversation>,
        shown: Option<&ConversationId>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = Theme::of(cx);
        let color = &theme.color;
        let narrow = is_narrow(window);
        let scale = theme.scale(narrow);
        let rows: Vec<_> = conversations
            .into_iter()
            .map(|conversation| {
                let selected = shown == Some(&conversation.id);
                div()
                    .id(conversation.id.0.clone())
                    .role(Role::ListItem)
                    .aria_label(format!("{}: {}", conversation.agent, conversation.preview))
                    .aria_selected(selected)
                    .debug_selector(|| format!("open-{}", conversation.id.0))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .min_h(TOUCH)
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .map(|row| {
                        if selected {
                            row.bg(color.flat_select)
                        } else {
                            row.hover(|style| style.bg(color.hover_bg))
                        }
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(scale.label.size)
                                    .line_height(scale.label.line)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(conversation.agent.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(scale.meta.size)
                                    .line_height(scale.meta.line)
                                    .text_color(color.muted)
                                    .child(conversation.time.clone()),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(scale.sub.size)
                            .line_height(scale.sub.line)
                            .text_color(color.muted)
                            .child(conversation.preview.clone()),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.select(&conversation, window, cx)))
            })
            .collect();
        div()
            .id("conversations")
            .role(Role::List)
            .aria_label("대화")
            .debug_selector(|| "conversations".into())
            .flex()
            .flex_col()
            .gap(px(4.))
            .h_full()
            .p(px(8.))
            .overflow_y_scroll()
            .bg(color.canvas)
            .map(|list| {
                if narrow {
                    list.w_full()
                } else {
                    list.w(px(270.)).flex_none().border_r_1().border_color(color.divider)
                }
            })
            .child(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .text_size(scale.title.size)
                    .line_height(scale.title.line)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("대화"),
            )
            .children(rows)
    }

    fn notice(&self, notice: SharedString, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = Theme::of(cx);
        let sub = theme.scale(narrow).sub;
        div()
            .id("notice")
            .role(Role::Status)
            .aria_label(notice.clone())
            .debug_selector(|| "notice".into())
            .flex_none()
            .w_full()
            .px(px(20.))
            .py(px(8.))
            .border_b_1()
            .border_color(theme.color.divider)
            .bg(theme.color.accent_soft)
            .text_size(sub.size)
            .line_height(sub.line)
            .child(notice)
    }

    fn conversation(
        &mut self,
        conversation: &Conversation,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let thread = self.thread(conversation, window, cx);
        self.feed.update(cx, |feed, _| feed.open(&conversation.id));
        let theme = Theme::of(cx);
        let narrow = is_narrow(window);
        let title = theme.scale(narrow).title;
        let back = narrow.then(|| {
            div()
                .id("back")
                .role(Role::Button)
                .aria_label("대화 목록")
                .debug_selector(|| "back".into())
                .flex()
                .items_center()
                .justify_center()
                .size(TOUCH)
                .text_color(theme.color.accent)
                .cursor_pointer()
                .child("‹")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open = None;
                    cx.notify();
                }))
        });
        div()
            .debug_selector(|| "conversation".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.color.talk_ground)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(52.))
                    .px(if narrow { px(4.) } else { px(32.) })
                    .border_b_1()
                    .border_color(theme.color.divider)
                    .text_size(title.size)
                    .line_height(title.line)
                    .font_weight(FontWeight::SEMIBOLD)
                    .children(back)
                    .child(div().min_w_0().truncate().child(conversation.agent.clone())),
            )
            .child(thread)
    }
}

fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < TWO_COLUMNS_FROM
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = is_narrow(window);
        let conversations = self.feed.read(cx).conversations();
        let find = |id: &Option<ConversationId>| {
            conversations
                .iter()
                .find(|conversation| Some(&conversation.id) == id.as_ref())
        };
        let unasked = || find(&self.last_shown).or(conversations.first()).filter(|_| !narrow);
        let shown = find(&self.open).or_else(unasked).cloned();
        if let Some(shown) = &shown {
            self.last_shown = Some(shown.id.clone());
        }
        let list = (!narrow || shown.is_none()).then(|| {
            let shown = shown.as_ref().map(|conversation| &conversation.id);
            self.conversation_list(conversations, shown, window, cx)
        });
        let conversation = shown.map(|conversation| self.conversation(&conversation, window, cx));
        let edges = window.insets().effective();
        let notice = self
            .feed
            .read(cx)
            .notice()
            .map(|notice| self.notice(notice, narrow, cx));
        let color = &Theme::of(cx).color;
        div()
            .flex()
            .flex_col()
            .size_full()
            .pt(edges.top)
            .pr(edges.right)
            .pb(edges.bottom)
            .pl(edges.left)
            .bg(if narrow && conversation.is_some() {
                color.talk_ground
            } else {
                color.canvas
            })
            .text_color(color.text)
            .when_some(self.font_family.clone(), |root, family| root.font_family(family))
            .children(notice)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .children(list)
                    .children(conversation),
            )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    use super::*;
    use crate::{field, source::ConversationSource, synthetic::SyntheticSource};

    impl Root {
        pub(crate) fn shown_thread(&self, id: &ConversationId) -> Entity<Thread> {
            self.threads[id].clone()
        }
    }

    pub(crate) fn open_window(
        cx: &mut TestAppContext,
        source: &SyntheticSource,
        open: Option<ConversationId>,
        width: f32,
    ) -> (Entity<Root>, VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Theme::from_tokens());
            field::bind_keys(cx);
        });
        let source = Box::new(source.clone());
        let window = cx.open_window(gpui::size(px(width), px(600.)), |_, cx| {
            let feed = cx.new(|cx| Feed::new(source, cx));
            Root::new(feed, open, None, cx)
        });
        let root = window.root(cx).unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        (root, cx)
    }

    /// Whether the list and a conversation are drawn.
    fn columns(cx: &mut VisualTestContext) -> (bool, bool) {
        cx.run_until_parked();
        let list = cx.debug_bounds("conversations").is_some();
        (list, cx.debug_bounds("conversation").is_some())
    }

    #[gpui::test]
    fn shows_two_columns_from_760_px_and_one_below(cx: &mut TestAppContext) {
        let (_, mut cx) = open_window(cx, &SyntheticSource::default(), None, 760.);
        assert_eq!(columns(&mut cx), (true, true));
        cx.simulate_resize(gpui::size(px(759.), px(600.)));
        assert_eq!(columns(&mut cx), (true, false));

        let row = cx.debug_bounds("open-library").expect("a row to press");
        cx.simulate_click(row.center(), Modifiers::default());
        assert_eq!(columns(&mut cx), (false, true));

        let back = cx.debug_bounds("back").expect("a way back to the list");
        cx.simulate_click(back.center(), Modifiers::default());
        assert_eq!(columns(&mut cx), (true, false));
    }

    #[gpui::test]
    fn a_new_agent_does_not_take_the_place_of_the_conversation_shown(cx: &mut TestAppContext) {
        let source = SyntheticSource::default();
        let (root, mut cx) = open_window(cx, &source, None, 900.);
        let garden = ConversationId("garden".into());
        let shown = |cx: &VisualTestContext| root.read_with(cx, |root, _| root.last_shown.clone());
        assert_eq!(shown(&cx), Some(garden.clone()));
        let thread = root.read_with(&cx, |root, _| root.shown_thread(&garden));
        cx.update(|window, cx| thread.update(cx, |thread, cx| thread.focus_field(window, cx)));
        cx.simulate_input("half a ");

        source.add_first("aaa", "Aru");
        cx.run_until_parked();
        assert_eq!(shown(&cx), Some(garden));
        cx.simulate_input("sentence");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let first = source
            .messages(&ConversationId("garden".into()))
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(first.text, "half a sentence");
    }

    #[gpui::test]
    fn a_wide_window_starts_with_the_conversation_kept_from_the_last_time(cx: &mut TestAppContext) {
        let mut source = SyntheticSource::default();
        let library = ConversationId("library".into());
        assert_ne!(source.conversations()[0].id, library);
        source.open(&library);
        let (root, cx) = open_window(cx, &source, None, 900.);
        assert_eq!(
            root.read_with(&cx, |root, _| root.last_shown.clone()),
            Some(library.clone())
        );
        assert_eq!(source.opened(), Some(library));
    }

    #[gpui::test]
    fn a_removed_device_keeps_no_thread(cx: &mut TestAppContext) {
        let source = SyntheticSource::default();
        let (root, mut cx) = open_window(cx, &source, None, 900.);
        let thread = root.read_with(&cx, |root, _| root.threads.values().next().unwrap().downgrade());
        source.forget_all();
        assert_eq!(columns(&mut cx), (true, false));
        assert!(thread.upgrade().is_none(), "its messages and draft are gone");
    }
}
