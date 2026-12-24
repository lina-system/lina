// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One conversation: its messages and the composer under them (docs/design/chat.md).

use gpui::{
    AnyElement, Context, Div, Entity, Focusable, FollowMode, FontWeight, ListAlignment, ListState, Role, SharedString,
    Stateful, Subscription, Window, div, list, prelude::*, px, relative,
};

use crate::{
    field::{MessageField, Submit},
    outbox::{Outbox, Row, Stage},
    source::{Author, Conversation, ConversationId, Feed, Message, MessageId, NotSent, Outgoing, Taken},
    theme::{COLUMN_MAX, RADIUS_BUBBLE, RADIUS_CARD, TOUCH, TWO_COLUMNS_FROM, Theme},
    transcript,
};

/// How strongly a button is drawn while it waits for the message on its way.
const WAITING: f32 = 0.5;
/// How strongly a message is drawn on its way, and when nobody answered. The web app uses the same.
const ON_ITS_WAY: f32 = 0.6;
const NOT_SENT: f32 = 0.88;

/// Words the core refused while newer ones were in the field.
struct Refused {
    words: SharedString,
    reason: SharedString,
}

pub struct Thread {
    id: ConversationId,
    agent: SharedString,
    feed: Entity<Feed>,
    field: Entity<MessageField>,
    /// The history as it was last read. `None` before that.
    history: Option<Vec<Message>>,
    outbox: Outbox,
    /// What the list draws: the history and the outbox.
    rows: Vec<Row>,
    list: ListState,
    /// Messages that arrived while the reader was further up.
    unseen: usize,
    /// A message is on its way. The next one waits until that is answered or given up, to keep the order.
    sending: bool,
    /// They wait above the composer until the field is free.
    refused: Vec<Refused>,
    /// Why the words that are back in the field were refused.
    refusal: Option<SharedString>,
    _subscriptions: [Subscription; 2],
}

impl Thread {
    pub fn new(conversation: &Conversation, feed: Entity<Feed>, window: &Window, cx: &mut Context<Self>) -> Self {
        let placeholder = format!("{}에게 메시지", conversation.agent);
        let field = cx.new(|cx| MessageField::new(placeholder.into(), cx));
        let history = feed.read(cx).messages(&conversation.id);
        let outbox = Outbox::default();
        let rows = outbox.rows(history.as_deref().unwrap_or_default());
        let list = ListState::new(rows.len(), ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        let _subscriptions = [
            cx.observe(&feed, |this, feed, cx| {
                if let Some(messages) = feed.read(cx).messages(&this.id) {
                    this.show(messages, cx);
                }
            }),
            cx.subscribe_in(&field, window, |this, _, Submit(text), window, cx| {
                let message = this.feed.read(cx).compose(&this.id, text.clone());
                this.send(message, window, cx);
                // The field is free now.
                if !this.refused.is_empty() {
                    this.write_again(0, window, cx);
                }
            }),
        ];
        Self {
            id: conversation.id.clone(),
            agent: conversation.agent.clone(),
            feed,
            field,
            history,
            outbox,
            rows,
            list,
            unseen: 0,
            sending: false,
            refused: Vec::new(),
            refusal: None,
            _subscriptions,
        }
    }

    pub fn focus_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.field.focus_handle(cx), cx);
    }

    fn send(&mut self, message: Outgoing, window: &Window, cx: &mut Context<Self>) {
        let id = message.id.clone();
        let answer = (message.post)();
        self.refusal = None;
        self.hold(true, cx);
        self.outbox.send(message);
        self.update_rows(cx);
        self.back_to_latest(cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| this.settle(&id, answer, window, cx))
                // The window closed meanwhile.
                .ok();
        })
        .detach();
    }

    fn send_again(&mut self, id: &MessageId, window: &Window, cx: &mut Context<Self>) {
        if !self.sending
            && let Some(message) = self.outbox.not_sent(id)
        {
            self.send(message, window, cx);
        }
    }

    fn settle(&mut self, id: &MessageId, answer: Result<Taken, NotSent>, window: &mut Window, cx: &mut Context<Self>) {
        self.hold(false, cx);
        if let Some((words, reason)) = self.outbox.settle(id, answer, self.history.as_deref()) {
            self.refused.push(Refused { words, reason });
            if self.field.read(cx).text().is_empty() {
                self.write_again(self.refused.len() - 1, window, cx);
            }
        }
        self.update_rows(cx);
    }

    /// Refused words return to the field, in front of what is in it.
    fn write_again(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Refused { words, reason } = self.refused.remove(row);
        self.field.update(cx, |field, cx| field.put_back(&words, window, cx));
        self.refusal = Some(reason);
        cx.notify();
    }

    fn hold(&mut self, sending: bool, cx: &mut Context<Self>) {
        self.sending = sending;
        self.field.update(cx, |field, _| field.hold(sending));
    }

    fn show(&mut self, history: Vec<Message>, cx: &mut Context<Self>) {
        let before = self.history.take().unwrap_or_default();
        let unsure = self.outbox.follow(&before, &history);
        if !before.is_empty() && !self.list.is_following_tail() {
            let change = transcript::compare(&before, &history);
            let at_the_end = change.splices.last().filter(|last| last.replaced.end == before.len());
            let arrived = &history[history.len() - at_the_end.map_or(0, |last| last.count)..];
            // The owner's own messages were drawn before the history had them.
            let drawn = |message: &Message| self.rows.iter().any(|row| row.message.id == message.id);
            self.unseen += arrived.iter().filter(|message| !drawn(message)).count();
        }
        self.history = Some(history);
        self.update_rows(cx);
        for message in unsure {
            cx.spawn(async move |this, cx| {
                if (message.arrived)().await {
                    this.update(cx, |this, cx| {
                        this.outbox.remove(&message.id);
                        this.update_rows(cx);
                    })
                    .ok();
                }
            })
            .detach();
        }
    }

    /// The list holds its place by row, so rows that stay keep their identity and only new ones are
    /// spliced in. It follows the end by itself while the reader is there.
    fn update_rows(&mut self, cx: &mut Context<Self>) {
        let rows = self.outbox.rows(self.history.as_deref().unwrap_or_default());
        let change = transcript::compare(&self.rows, &rows);
        self.rows = rows;
        // From the end up, so the rows still to splice keep their numbers.
        for splice in change.splices.into_iter().rev() {
            self.list.splice(splice.replaced, splice.count);
        }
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
        let Row { message, stage } = &self.rows[row];
        let above = row.checked_sub(1).map(|row| self.rows[row].message.author);
        let continues = above == Some(message.author);
        let body = div()
            .text_size(scale.body.size)
            .line_height(scale.body.line)
            .child(message.text.clone());
        let (speaker, content) = match message.author {
            Author::Owner => (
                SharedString::from("나"),
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.))
                    .child(
                        body.max_w(relative(0.75))
                            .px(px(15.))
                            .py(px(9.))
                            .rounded(RADIUS_BUBBLE)
                            .bg(color.talk_bubble)
                            .map(|bubble| match stage {
                                Some(Stage::OnItsWay) => bubble.opacity(ON_ITS_WAY),
                                Some(Stage::NotSent) => bubble.opacity(NOT_SENT),
                                Some(Stage::Awaited | Stage::Kept) | None => bubble,
                            }),
                    )
                    .when(*stage == Some(Stage::NotSent), |turn| {
                        turn.child(self.not_sent(message, narrow, cx))
                    }),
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
        let last = row + 1 == self.rows.len();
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

    /// The line under a message nobody answered.
    fn not_sent(&self, message: &Message, narrow: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = Theme::of(cx);
        let sub = theme.scale(narrow).sub;
        let id = message.id.clone();
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(sub.size)
            .line_height(sub.line)
            .child(div().text_color(theme.color.muted).child("보내지 못함"))
            .child(
                text_button("send-again", "다시 보내기", &message.text, theme)
                    .when(self.sending, |button| button.opacity(WAITING))
                    .on_click(cx.listener(move |this, _, window, cx| this.send_again(&id, window, cx))),
            )
    }

    /// What the core refused: the reason, and the words as long as they are not back in the field.
    fn refusals(&self, narrow: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = Theme::of(cx);
        let sub = theme.scale(narrow).sub;
        let why = |reason: &SharedString| {
            div()
                .id("refusal")
                .role(Role::Alert)
                .aria_label(reason.clone())
                .debug_selector(|| "refusal".into())
                .text_color(theme.color.error_text)
                .child(reason.clone())
        };
        let waiting = self.refused.iter().enumerate().map(|(row, Refused { words, reason })| {
            let write_again = cx.listener(move |this, _, window, cx| this.write_again(row, window, cx));
            div()
                .id(("refused", row))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(words.clone()))
                        .child(why(reason)),
                )
                .child(text_button("write-again", "다시 쓰기", words, theme).on_click(write_again))
        });
        div()
            .w_full()
            .max_w(COLUMN_MAX)
            .mx_auto()
            .pl(px(16.))
            .text_size(sub.size)
            .line_height(sub.line)
            .children(waiting)
            .children(self.refusal.as_ref().map(|reason| why(reason).pb(px(6.))))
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

/// A small button of words. `about` tells a screen reader which of several it is.
fn text_button(name: &'static str, label: &'static str, about: &SharedString, theme: &Theme) -> Stateful<Div> {
    div()
        .id(name)
        .role(Role::Button)
        .aria_label(format!("{label}: {about}"))
        .debug_selector(|| name.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(TOUCH)
        .min_w(TOUCH)
        .px(px(8.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.color.accent)
        .cursor_pointer()
        .child(label)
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
                    .child(self.refusals(narrow, cx))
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
        Bounds, Entity, EntityInputHandler, KeyDownEvent, Keystroke, Modifiers, Pixels, ScrollDelta, ScrollEvent,
        TestAppContext, VisualTestContext, point, px,
    };

    use super::Thread;
    use crate::{
        outbox::{Row, Stage},
        root::{Root, tests::open_window},
        source::{Author, ConversationId, ConversationSource, MessageId, NotSent, Taken},
        synthetic::{Posted, SyntheticSource},
    };

    fn open_long_window(cx: &mut TestAppContext) -> (SyntheticSource, ConversationId, Entity<Root>, VisualTestContext) {
        let source = SyntheticSource::default();
        let id = source.add_conversation("long", "Ryu");
        for n in 0..60 {
            source.receive(&id, Author::Agent, format!("Note {n}"));
        }
        let (root, cx) = open_window(cx, &source, Some(id.clone()), 900.);
        cx.run_until_parked();
        (source, id, root, cx)
    }

    fn open_long_thread(
        cx: &mut TestAppContext,
    ) -> (SyntheticSource, ConversationId, Entity<Thread>, VisualTestContext) {
        let (source, id, root, cx) = open_long_window(cx);
        let thread = root.read_with(&cx, |root, _| root.shown_thread(&id));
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
            (thread.rows[row].message.id.clone(), bounds.top())
        })
    }

    fn end_is_shown(thread: &Entity<Thread>, cx: &VisualTestContext) -> bool {
        thread.read_with(cx, |thread, _| {
            let last = thread.list.bounds_for_item(thread.rows.len() - 1);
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
    fn a_message_that_goes_as_another_comes_does_not_move_what_is_read(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = open_long_thread(cx);
        scroll(&mut cx, 700.);
        let place = reading_place(&thread, &cx);
        // The first one goes when the conversation is longer than a read, any other when it is forgotten.
        for (row, unseen) in [(0, 1), (2, 2)] {
            source.forget(&id, row);
            source.receive(&id, Author::Agent, "A new note");
            cx.run_until_parked();
            assert_eq!(reading_place(&thread, &cx), place, "row {row}");
            assert_eq!(thread.read_with(&cx, |thread, _| thread.unseen), unseen, "row {row}");
        }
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

        first.answer.send(Ok(Taken::InHistory)).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let second = source.take_posted().pop().expect("the second is posted");
        assert_eq!(second.text, "second");
        assert_eq!(written(&thread, &cx), "");
        second.answer.send(Ok(Taken::InHistory)).unwrap();
        cx.run_until_parked();
    }

    fn post(source: &SyntheticSource, cx: &mut VisualTestContext, text: &str) -> Posted {
        cx.simulate_input(text);
        cx.simulate_keystrokes("enter");
        let posted = source.take_posted().pop().expect("the message is posted");
        assert_eq!(posted.text, text);
        posted
    }

    fn press(cx: &mut VisualTestContext, name: &'static str) {
        let button = cx.debug_bounds(name).expect(name);
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
    }

    fn answer(posted: Posted, answer: Result<Taken, NotSent>, cx: &mut VisualTestContext) {
        posted.answer.send(answer).unwrap();
        cx.run_until_parked();
    }

    /// The last rows of the thread. The history's own have no stage.
    fn end_of(thread: &Entity<Thread>, cx: &VisualTestContext, count: usize) -> Vec<(&'static str, Option<Stage>)> {
        thread.read_with(cx, |thread, _| {
            let rows = &thread.rows[thread.rows.len() - count..];
            let row = |row: &Row| (&*row.message.text.to_string().leak(), row.stage);
            rows.iter().map(row).collect()
        })
    }

    fn last_bounds(thread: &Entity<Thread>, cx: &VisualTestContext) -> Bounds<Pixels> {
        thread.read_with(cx, |thread, _| {
            thread
                .list
                .bounds_for_item(thread.rows.len() - 1)
                .expect("the last row is drawn")
        })
    }

    #[gpui::test]
    fn a_message_on_its_way_is_drawn_at_once_and_the_history_takes_its_place(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = write_with_held_posts(cx);
        // The answer comes first, then the history shows the message. After that the other way round.
        for (text, answer_first) in [("good morning", true), ("good evening", false)] {
            let posted = post(&source, &mut cx, text);
            let rows = thread.read_with(&cx, |thread, _| thread.rows.len());
            assert_eq!(end_of(&thread, &cx, 1), [(text, Some(Stage::OnItsWay))]);
            assert!(end_is_shown(&thread, &cx));
            assert!(cx.debug_bounds("send-again").is_none(), "no line under it");
            let place = last_bounds(&thread, &cx);

            let (message, words) = (posted.id.clone(), posted.text.clone());
            if answer_first {
                answer(posted, Ok(Taken::InHistory), &mut cx);
                assert_eq!(end_of(&thread, &cx, 1), [(text, Some(Stage::Awaited))]);
                assert_eq!(last_bounds(&thread, &cx), place);
                source.take(&id, message, words);
            } else {
                source.take(&id, message, words);
                cx.run_until_parked();
                assert_eq!(end_of(&thread, &cx, 1), [(text, None)]);
                answer(posted, Ok(Taken::InHistory), &mut cx);
            }
            cx.run_until_parked();
            assert_eq!(end_of(&thread, &cx, 1), [(text, None)]);
            assert_eq!(last_bounds(&thread, &cx), place);
            assert_eq!(thread.read_with(&cx, |thread, _| thread.rows.len()), rows, "drawn once");
        }
    }

    #[gpui::test]
    fn a_message_nobody_answered_stays_where_it_was_until_it_is_sent_again(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = write_with_held_posts(cx);
        let lost = post(&source, &mut cx, "good morning");
        let message = lost.id.clone();
        answer(lost, Err(NotSent::Unanswered), &mut cx);
        assert_eq!(written(&thread, &cx), "", "the field stays free");
        source.receive(&id, Author::Agent, "news");
        cx.run_until_parked();
        let marked = [("good morning", Some(Stage::NotSent)), ("news", None)];
        assert_eq!(end_of(&thread, &cx, 2), marked);
        let button = cx.debug_bounds("send-again").expect("a way to send it again");
        assert_eq!(button.size.height, px(44.));

        // While the next message is on its way it waits, which keeps the order.
        let next = post(&source, &mut cx, "next");
        press(&mut cx, "send-again");
        assert!(source.take_posted().is_empty());
        answer(next, Ok(Taken::Elsewhere), &mut cx);

        press(&mut cx, "send-again");
        let again = source.take_posted().pop().expect("it is posted again");
        assert_eq!((&again.id, &*again.text), (&message, "good morning"));
        assert!(cx.debug_bounds("send-again").is_none());
        assert_eq!(end_of(&thread, &cx, 1), [("good morning", Some(Stage::OnItsWay))]);
        source.take(&id, again.id.clone(), again.text.clone());
        answer(again, Ok(Taken::InHistory), &mut cx);
        let all = [("news", None), ("next", Some(Stage::Kept)), ("good morning", None)];
        assert_eq!(end_of(&thread, &cx, 3), all);
    }

    #[gpui::test]
    fn a_message_the_history_has_is_not_marked_as_not_sent(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = write_with_held_posts(cx);
        // The mark is there first, then the history shows the message. After that the other way round.
        for marked_first in [true, false] {
            let posted = post(&source, &mut cx, "good morning");
            let (message, words) = (posted.id.clone(), posted.text.clone());
            if marked_first {
                answer(posted, Err(NotSent::Unanswered), &mut cx);
                assert!(cx.debug_bounds("send-again").is_some());
                source.take(&id, message, words);
                cx.run_until_parked();
            } else {
                source.take(&id, message, words);
                cx.run_until_parked();
                answer(posted, Err(NotSent::Unanswered), &mut cx);
            }
            assert!(cx.debug_bounds("send-again").is_none(), "{marked_first}");
            assert_eq!(end_of(&thread, &cx, 1), [("good morning", None)]);
        }

        // It arrived, but so much followed that the history was not read that far back.
        for known in [Err(NotSent::Unanswered), Ok(Taken::InHistory)] {
            let posted = post(&source, &mut cx, "good night");
            source.hold_further_back(posted.id.clone());
            answer(posted, known, &mut cx);
            source.jump(&id, &["much", "later"]);
            cx.run_until_parked();
            assert_eq!(end_of(&thread, &cx, 2), [("much", None), ("later", None)]);
            assert!(cx.debug_bounds("send-again").is_none());
        }

        // The same, but it never arrived.
        let posted = post(&source, &mut cx, "good night");
        answer(posted, Err(NotSent::Unanswered), &mut cx);
        source.jump(&id, &["later", "still"]);
        cx.run_until_parked();
        assert_eq!(end_of(&thread, &cx, 1), [("good night", Some(Stage::NotSent))]);
    }

    #[gpui::test]
    fn a_message_of_the_owner_that_reaches_the_history_is_not_unread(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = write_with_held_posts(cx);
        let posted = post(&source, &mut cx, "good morning");
        scroll(&mut cx, 700.);
        source.take(&id, posted.id.clone(), posted.text.clone());
        answer(posted, Ok(Taken::InHistory), &mut cx);
        assert_eq!(thread.read_with(&cx, |thread, _| thread.unseen), 0);
        source.receive(&id, Author::Agent, "good morning to you");
        cx.run_until_parked();
        assert_eq!(thread.read_with(&cx, |thread, _| thread.unseen), 1);
    }

    #[gpui::test]
    fn a_message_that_went_elsewhere_stays_in_the_thread(cx: &mut TestAppContext) {
        let (source, id, thread, mut cx) = write_with_held_posts(cx);
        let routed = post(&source, &mut cx, "remind me");
        answer(routed, Ok(Taken::Elsewhere), &mut cx);
        source.receive(&id, Author::Agent, "later");
        cx.run_until_parked();
        let both = [("remind me", Some(Stage::Kept)), ("later", None)];
        assert_eq!(end_of(&thread, &cx, 2), both);
        assert!(cx.debug_bounds("send-again").is_none());
    }

    #[gpui::test]
    fn refused_words_return_to_the_field_and_replace_nothing_in_it(cx: &mut TestAppContext) {
        let (source, _, thread, mut cx) = write_with_held_posts(cx);
        let refused = || Err(NotSent::Refused("busy".into()));
        let rows = thread.read_with(&cx, |thread, _| thread.rows.clone());
        let first = post(&source, &mut cx, "first");
        answer(first, refused(), &mut cx);
        assert_eq!(written(&thread, &cx), "first");
        assert!(cx.debug_bounds("refusal").is_some());
        assert!(
            thread.read_with(&cx, |thread, _| thread.rows == rows),
            "nothing is marked"
        );

        // Newer words are in the field: the refused ones wait beside it until those are sent.
        cx.simulate_keystrokes("enter");
        let first = source.take_posted().pop().expect("the first is posted");
        assert!(cx.debug_bounds("refusal").is_none());
        cx.simulate_input("second");
        answer(first, refused(), &mut cx);
        assert_eq!(written(&thread, &cx), "second");
        assert!(cx.debug_bounds("write-again").is_some());
        cx.simulate_keystrokes("enter");
        let second = source.take_posted().pop().expect("the second is posted");
        assert_eq!(second.text, "second");
        cx.run_until_parked();
        assert_eq!(written(&thread, &cx), "first");
        assert!(cx.debug_bounds("write-again").is_none());

        // Or until the owner asks for them.
        answer(second, refused(), &mut cx);
        press(&mut cx, "write-again");
        assert_eq!(written(&thread, &cx), "second first");
    }

    #[gpui::test]
    fn a_conversation_that_is_left_keeps_its_messages_on_their_way(cx: &mut TestAppContext) {
        let (source, id, root, mut cx) = open_long_window(cx);
        let thread = root.read_with(&cx, |root, _| root.shown_thread(&id));
        source.hold_posts();
        cx.update(|window, cx| thread.update(cx, |thread, cx| thread.focus_field(window, cx)));
        for taken in [true, false] {
            let posted = post(&source, &mut cx, "good morning");
            cx.simulate_input("draft");
            press(&mut cx, "open-library");
            press(&mut cx, "open-long");
            assert_eq!(end_of(&thread, &cx, 1), [("good morning", Some(Stage::OnItsWay))]);
            press(&mut cx, "open-library");
            if taken {
                source.take(&id, posted.id.clone(), posted.text.clone());
                answer(posted, Ok(Taken::InHistory), &mut cx);
            } else {
                answer(posted, Err(NotSent::Unanswered), &mut cx);
            }
            press(&mut cx, "open-long");
            let stage = (!taken).then_some(Stage::NotSent);
            assert_eq!(end_of(&thread, &cx, 1), [("good morning", stage)]);
            assert_eq!(cx.debug_bounds("send-again").is_some(), !taken);
            assert_eq!(written(&thread, &cx), "draft");
            cx.simulate_keystrokes("backspace backspace backspace backspace backspace");
            assert_eq!(written(&thread, &cx), "");
        }
    }

    #[gpui::test]
    fn an_agent_that_leaves_the_list_and_returns_still_has_the_messages_sent_to_it(cx: &mut TestAppContext) {
        let (source, id, root, mut cx) = open_long_window(cx);
        let thread = root.read_with(&cx, |root, _| root.shown_thread(&id));
        source.hold_posts();
        cx.update(|window, cx| thread.update(cx, |thread, cx| thread.focus_field(window, cx)));
        let routed = post(&source, &mut cx, "remind me");
        answer(routed, Ok(Taken::Elsewhere), &mut cx);
        // Two of them, so each button must act on its own message.
        let [first, second] = ["first", "second"].map(|text| {
            let lost = post(&source, &mut cx, text);
            let id = lost.id.clone();
            answer(lost, Err(NotSent::Unanswered), &mut cx);
            id
        });
        source.swap_away();
        cx.run_until_parked();
        assert!(cx.debug_bounds("conversation").is_none());
        source.swap_away();
        cx.run_until_parked();

        let thread = root.read_with(&cx, |root, _| root.shown_thread(&id));
        let lost = Some(Stage::NotSent);
        let all = [("remind me", Some(Stage::Kept)), ("first", lost), ("second", lost)];
        assert_eq!(end_of(&thread, &cx, 3), all);
        for (message, text) in [(second, "second"), (first, "first")] {
            // The button drawn last under this name is the one of the last message that nobody answered.
            press(&mut cx, "send-again");
            let again = source.take_posted().pop().expect("it is posted again");
            assert_eq!((again.id.clone(), &*again.text), (message, text));
            answer(again, Ok(Taken::InHistory), &mut cx);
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
