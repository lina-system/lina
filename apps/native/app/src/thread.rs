// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One conversation: its messages and the composer under them (docs/design/chat.md).

use gpui::{
    AnyElement, Context, Entity, Focusable, FollowMode, FontWeight, ListAlignment, ListState, Role, SharedString,
    Subscription, Window, div, list, prelude::*, px, relative,
};

use crate::{
    field::{MessageField, Submit},
    source::{Author, Conversation, ConversationId, Feed, Message, NotSent, Outgoing},
    theme::{COLUMN_MAX, RADIUS_BUBBLE, RADIUS_CARD, TOUCH, TWO_COLUMNS_FROM, Theme},
    transcript,
};

/// How strongly a button is drawn while it waits for the message on its way.
const WAITING: f32 = 0.5;

pub struct Thread {
    id: ConversationId,
    agent: SharedString,
    feed: Entity<Feed>,
    field: Entity<MessageField>,
    messages: Vec<Message>,
    list: ListState,
    /// Messages that arrived while the reader was further up.
    unseen: usize,
    /// Messages that failed, and why. They stay here until they are sent again or the history has them.
    not_sent: Vec<(Outgoing, SharedString)>,
    /// A message is on its way. The next one waits for it, so they arrive in the order they were written.
    sending: bool,
    _subscriptions: [Subscription; 2],
}

impl Thread {
    pub fn new(conversation: &Conversation, feed: Entity<Feed>, cx: &mut Context<Self>) -> Self {
        let placeholder = format!("{}에게 메시지", conversation.agent);
        let field = cx.new(|cx| MessageField::new(placeholder.into(), cx));
        let messages = feed.read(cx).messages(&conversation.id).unwrap_or_default();
        let list = ListState::new(messages.len(), ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        let _subscriptions = [
            cx.observe(&feed, |this, feed, cx| {
                if let Some(messages) = feed.read(cx).messages(&this.id) {
                    this.show(messages, cx);
                }
            }),
            cx.subscribe(&field, |this, _, Submit(text), cx| {
                let message = this.feed.read(cx).compose(&this.id, text.clone());
                this.send(message, cx);
            }),
        ];
        Self {
            id: conversation.id.clone(),
            agent: conversation.agent.clone(),
            feed,
            field,
            messages,
            list,
            unseen: 0,
            not_sent: Vec::new(),
            sending: false,
            _subscriptions,
        }
    }

    pub fn focus_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.field.focus_handle(cx), cx);
    }

    fn send(&mut self, message: Outgoing, cx: &mut Context<Self>) {
        self.set_sending(true, cx);
        self.back_to_latest(cx);
        let sent = (message.post)();
        cx.spawn(async move |this, cx| {
            let sent = sent.await;
            this.update(cx, |this, cx| {
                this.set_sending(false, cx);
                // The history may have shown it before the answer was given up.
                if let Err(NotSent(reason)) = sent
                    && !holds(&this.messages, &message)
                {
                    this.not_sent.push((message, reason));
                }
            })
            // The window closed meanwhile.
            .ok();
        })
        .detach();
    }

    fn send_again(&mut self, row: usize, cx: &mut Context<Self>) {
        if !self.sending {
            let (message, _) = self.not_sent.remove(row);
            self.send(message, cx);
        }
    }

    fn set_sending(&mut self, sending: bool, cx: &mut Context<Self>) {
        self.sending = sending;
        self.field.update(cx, |field, _| field.hold(sending));
        cx.notify();
    }

    /// The list holds its place by row, so rows that stay keep their identity and only new ones are
    /// spliced in. It follows the end by itself while the reader is there.
    fn show(&mut self, messages: Vec<Message>, cx: &mut Context<Self>) {
        let change = transcript::compare(&self.messages, &messages);
        let arrived = change.replaced.end == self.messages.len() && !self.messages.is_empty();
        if arrived && !self.list.is_following_tail() {
            self.unseen += change.count;
        }
        self.messages = messages;
        self.not_sent.retain(|(message, _)| !holds(&self.messages, message));
        self.list.splice(change.replaced, change.count);
        for row in change.resized {
            self.list.remeasure_items(row..row + 1);
        }
        cx.notify();
    }

    fn back_to_latest(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn message(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let color = &theme.color;
        let narrow = window.viewport_size().width < TWO_COLUMNS_FROM;
        let scale = theme.scale(narrow);
        let message = &self.messages[row];
        let above = row.checked_sub(1).map(|row| self.messages[row].author);
        let continues = above == Some(message.author);
        let body = div()
            .text_size(scale.body.size)
            .line_height(scale.body.line)
            .child(message.text.clone());
        let (speaker, content) = match message.author {
            Author::Owner => (
                SharedString::from("나"),
                div().flex().justify_end().child(
                    body.max_w(relative(0.75))
                        .px(px(15.))
                        .py(px(9.))
                        .rounded(RADIUS_BUBBLE)
                        .bg(color.talk_bubble),
                ),
            ),
            Author::Agent => (
                self.agent.clone(),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(!continues, |turn| {
                        turn.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .h(px(28.))
                                .child(
                                    div()
                                        .text_size(scale.sub.size)
                                        .line_height(scale.sub.line)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(self.agent.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(scale.meta.size)
                                        .line_height(scale.meta.line)
                                        .text_color(color.muted)
                                        .child(message.time.clone()),
                                ),
                        )
                    })
                    .child(body),
            ),
        };
        let last = row + 1 == self.messages.len();
        div()
            .id(message.id.0.clone())
            .role(Role::ListItem)
            .aria_label(format!("{speaker}: {}", message.text))
            .debug_selector(|| message.id.0.to_string())
            .w_full()
            .px(if narrow { px(16.) } else { px(32.) })
            .pt(if continues { px(8.) } else { px(16.) })
            .when(last, |row| row.pb(px(16.)))
            .child(div().w_full().max_w(COLUMN_MAX).mx_auto().child(content))
            .into_any_element()
    }

    fn latest_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = Theme::of(cx);
        let arrived = (self.unseen > 0).then(|| SharedString::from(self.unseen.to_string()));
        div()
            .id("latest")
            .role(Role::Button)
            .aria_label("최신 메시지로")
            .debug_selector(|| "latest".into())
            .absolute()
            .right_0()
            .bottom(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .h(TOUCH)
            .min_w(TOUCH)
            .px(px(8.))
            .rounded_full()
            .border_1()
            .border_color(theme.color.divider)
            .bg(theme.color.talk_ground)
            .hover(|style| style.bg(theme.color.hover_bg))
            .cursor_pointer()
            .child("↓")
            .children(arrived)
            .on_click(cx.listener(|this, _, _, cx| this.back_to_latest(cx)))
    }

    fn not_sent(&self, narrow: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = Theme::of(cx);
        let sub = theme.scale(narrow).sub;
        let rows = self.not_sent.iter().enumerate();
        rows.map(|(row, (message, reason))| {
            let text = &message.text;
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(16.))
                .text_size(sub.size)
                .line_height(sub.line)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(text.clone()))
                        .child(div().text_color(theme.color.muted).child(reason.clone())),
                )
                .child(
                    div()
                        .id(("send-again", row))
                        .role(Role::Button)
                        .aria_label(format!("다시 보내기: {text}"))
                        .debug_selector(move || format!("send-again-{row}"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(TOUCH)
                        .px(px(12.))
                        .text_color(theme.color.accent)
                        .cursor_pointer()
                        .when(self.sending, |button| button.opacity(WAITING))
                        .child("다시 보내기")
                        .on_click(cx.listener(move |this, _, _, cx| this.send_again(row, cx))),
                )
                .into_any_element()
        })
        .collect()
    }

    fn composer(&self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = Theme::of(cx);
        let color = &theme.color;
        let body = theme.scale(narrow).body;
        let focused = self.field.focus_handle(cx).is_focused(window);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .p(px(6.))
            .pl(px(16.))
            .rounded(RADIUS_CARD)
            .border_1()
            .border_color(if focused { color.accent } else { color.field_line })
            .bg(color.talk_raised)
            .text_size(body.size)
            .line_height(body.line)
            .child(div().flex_1().min_w_0().h(TOUCH).child(self.field.clone()))
            .child(
                div()
                    .id("send")
                    .role(Role::Button)
                    .aria_label("보내기")
                    .debug_selector(|| "send".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(TOUCH)
                    .rounded_full()
                    .bg(color.accent_fill)
                    .text_color(color.on_accent)
                    .cursor_pointer()
                    .when(self.sending, |button| button.opacity(WAITING))
                    .child("↑")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.field.update(cx, |field, cx| field.submit(window, cx));
                    })),
            )
    }
}

fn holds(messages: &[Message], sent: &Outgoing) -> bool {
    messages.iter().any(|message| message.id == sent.id)
}

impl Render for Thread {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width < TWO_COLUMNS_FROM;
        let following = self.list.is_following_tail();
        if following {
            self.unseen = 0;
        }
        let gutter = if narrow { px(16.) } else { px(32.) };
        let messages = list(self.list.clone(), cx.processor(Self::message)).size_full();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                div()
                    .id("messages")
                    .role(Role::List)
                    .aria_label(self.agent.clone())
                    .debug_selector(|| "messages".into())
                    .flex_1()
                    .min_h_0()
                    .child(messages),
            )
            .child(
                div()
                    .w_full()
                    .px(gutter)
                    .pt(px(8.))
                    .pb(px(if narrow { 8. } else { 22. }))
                    .child(
                        div()
                            .w_full()
                            .max_w(COLUMN_MAX)
                            .mx_auto()
                            .children(self.not_sent(narrow, cx)),
                    )
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .max_w(COLUMN_MAX)
                            .mx_auto()
                            .when(!following, |controls| {
                                // Stands above the composer, over the end of the thread.
                                controls.child(div().absolute().top_0().right_0().child(self.latest_button(cx)))
                            })
                            .child(self.composer(narrow, window, cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        Entity, EntityInputHandler, KeyDownEvent, Keystroke, Modifiers, Pixels, ScrollDelta, ScrollEvent,
        TestAppContext, VisualTestContext, point, px,
    };

    use super::Thread;
    use crate::{
        root::tests::open_window,
        source::{Author, ConversationId, ConversationSource, MessageId, NotSent},
        synthetic::SyntheticSource,
    };

    fn open_long_thread(
        cx: &mut TestAppContext,
    ) -> (SyntheticSource, ConversationId, Entity<Thread>, VisualTestContext) {
        let source = SyntheticSource::default();
        let id = source.add_conversation("long", "Ryu");
        for n in 0..60 {
            source.receive(&id, Author::Agent, format!("Note {n}"));
        }
        let (root, cx) = open_window(cx, &source, Some(id.clone()), 900.);
        let thread = root.read_with(&cx, |root, _| root.shown_thread(&id));
        cx.run_until_parked();
        (source, id, thread, cx)
    }

    fn scroll(cx: &mut VisualTestContext, by: f32) {
        let messages = cx.debug_bounds("messages").expect("the messages are drawn");
        cx.simulate_event(ScrollEvent {
            position: messages.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(by))),
            ..Default::default()
        });
        cx.run_until_parked();
    }

    /// The first message drawn whole, and where it is.
    fn reading_place(thread: &Entity<Thread>, cx: &VisualTestContext) -> (MessageId, Pixels) {
        thread.read_with(cx, |thread, _| {
            let row = thread.list.logical_scroll_top().item_ix + 1;
            let bounds = thread.list.bounds_for_item(row).expect("the row is drawn");
            (thread.messages[row].id.clone(), bounds.top())
        })
    }

    fn end_is_shown(thread: &Entity<Thread>, cx: &VisualTestContext) -> bool {
        thread.read_with(cx, |thread, _| {
            let last = thread.list.bounds_for_item(thread.messages.len() - 1);
            last.is_some_and(|last| last.bottom() <= thread.list.viewport_bounds().bottom() + px(1.))
        })
    }

    #[gpui::test]
    fn live_updates_do_not_move_what_is_being_read(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = open_long_thread(cx);
        scroll(&mut cx, 700.);
        let place = reading_place(&thread, &cx);

        source.receive(&id, Author::Agent, "A new note");
        cx.run_until_parked();
        assert_eq!(reading_place(&thread, &cx), place);

        source.extend_last(&id, &" that keeps growing".repeat(40));
        cx.run_until_parked();
        assert_eq!(reading_place(&thread, &cx), place);

        source.load_older(&id, 25);
        cx.run_until_parked();
        assert_eq!(reading_place(&thread, &cx), place);
        assert_eq!(thread.read_with(&cx, |thread, _| thread.unseen), 1);
    }

    #[gpui::test]
    fn follows_the_end_only_from_the_end(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = open_long_thread(cx);
        assert!(end_is_shown(&thread, &cx));
        source.receive(&id, Author::Agent, "A new note");
        source.extend_last(&id, &" that keeps growing".repeat(40));
        cx.run_until_parked();
        assert!(end_is_shown(&thread, &cx));
        assert!(cx.debug_bounds("latest").is_none());

        scroll(&mut cx, 700.);
        source.receive(&id, Author::Agent, "Not followed");
        cx.run_until_parked();
        assert!(!end_is_shown(&thread, &cx));

        let latest = cx.debug_bounds("latest").expect("a way back to the end");
        cx.simulate_click(latest.center(), Modifiers::default());
        source.receive(&id, Author::Agent, "Followed again");
        cx.run_until_parked();
        assert!(end_is_shown(&thread, &cx));

        // Scrolling back down by hand follows again as well.
        scroll(&mut cx, 700.);
        scroll(&mut cx, -5000.);
        source.receive(&id, Author::Agent, "Followed once more");
        cx.run_until_parked();
        assert!(end_is_shown(&thread, &cx));
    }

    #[gpui::test]
    fn enter_that_ends_a_composition_sends_nothing_and_the_next_sends_once(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = open_long_thread(cx);
        let sent = || {
            let messages = source.messages(&id).unwrap().into_iter();
            let mine = messages.filter(|message| message.author == Author::Owner);
            mine.map(|message| message.text.to_string()).collect::<Vec<_>>()
        };
        let field = thread.read_with(&cx, |thread, _| thread.field.clone());
        cx.update(|window, cx| {
            thread.update(cx, |thread, cx| thread.focus_field(window, cx));
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "네", Some(1..1), window, cx);
            });
        });
        cx.run_until_parked();

        // One native event: the input method commits and passes its Enter on.
        cx.update(|window, cx| {
            field.update(cx, |field, cx| field.replace_text_in_range(None, "네", window, cx));
            window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
        });
        cx.run_until_parked();
        assert!(sent().is_empty());

        cx.simulate_keystrokes("enter");
        assert_eq!(sent(), ["네"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(), ["네"]);
    }

    #[gpui::test]
    fn a_message_that_fails_stays_until_it_is_sent_again(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = open_long_thread(cx);
        source.refuse(Some("offline"));
        cx.update(|window, cx| thread.update(cx, |thread, cx| thread.focus_field(window, cx)));
        cx.simulate_input("good morning");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let last = |source: &SyntheticSource| source.messages(&id).unwrap().pop().unwrap().text;
        assert_ne!(last(&source), "good morning");

        source.refuse(None);
        let again = cx.debug_bounds("send-again-0").expect("a way to send it again");
        cx.simulate_click(again.center(), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(last(&source), "good morning");
        assert!(cx.debug_bounds("send-again-0").is_none());
    }

    /// A long thread with the caret in its field, on a source that leaves each answer to the test.
    fn write_with_held_posts(
        cx: &mut TestAppContext,
    ) -> (SyntheticSource, ConversationId, Entity<Thread>, VisualTestContext) {
        let (source, id, thread, mut cx) = open_long_thread(cx);
        source.hold_posts();
        cx.update(|window, cx| thread.update(cx, |thread, cx| thread.focus_field(window, cx)));
        (source, id, thread, cx)
    }

    fn written(thread: &Entity<Thread>, cx: &VisualTestContext) -> String {
        thread.read_with(cx, |thread, cx| thread.field.read(cx).text().to_owned())
    }

    #[gpui::test]
    fn a_message_waits_in_the_field_until_the_one_before_it_is_answered(cx: &mut TestAppContext) {
        let (source, _, thread, mut cx) = write_with_held_posts(cx);
        cx.simulate_input("first");
        cx.simulate_keystrokes("enter");
        let first = source.take_posted().pop().expect("the first is posted");
        assert_eq!(first.text, "first");

        cx.simulate_input("second");
        cx.simulate_keystrokes("enter");
        let send = cx.debug_bounds("send").expect("a send button");
        cx.simulate_click(send.center(), Modifiers::default());
        assert!(source.take_posted().is_empty());
        assert_eq!(written(&thread, &cx), "second");

        first.answer.send(Ok(())).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let second = source.take_posted().pop().expect("the second is posted");
        assert_eq!(second.text, "second");
        assert_eq!(written(&thread, &cx), "");
        second.answer.send(Ok(())).unwrap();
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_message_the_history_has_is_not_marked_as_not_sent(cx: &mut TestAppContext) {
        let (source, id, _, mut cx) = write_with_held_posts(cx);
        let lost = || Err(NotSent("no answer".into()));
        // The mark is there first, then the history shows the message. After that the other way round.
        for marked_first in [true, false] {
            cx.simulate_input("good morning");
            cx.simulate_keystrokes("enter");
            let posted = source.take_posted().pop().expect("the message is posted");
            if marked_first {
                posted.answer.send(lost()).unwrap();
                cx.run_until_parked();
                assert!(cx.debug_bounds("send-again-0").is_some());
                source.take(&id, posted.id, posted.text);
            } else {
                source.take(&id, posted.id, posted.text);
                cx.run_until_parked();
                posted.answer.send(lost()).unwrap();
            }
            cx.run_until_parked();
            assert!(cx.debug_bounds("send-again-0").is_none(), "{marked_first}");
        }
    }

    #[gpui::test]
    fn holding_enter_down_does_not_send_what_is_typed_next(cx: &mut TestAppContext) {
        let (source, _, thread, mut cx) = write_with_held_posts(cx);
        cx.simulate_input("typed while enter is down");
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        assert!(source.take_posted().is_empty());
        assert_eq!(written(&thread, &cx), "typed while enter is down");
    }
}
