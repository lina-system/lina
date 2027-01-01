// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_talk::sdk::*;

#[test]
fn only_the_latest_request_can_receive_one_answer() {
    let mut thread = Thread::new(1);
    let first = thread.start("Book dinner", 10);
    let other = Thread::new(2).start("Another question", 10);
    assert!(!thread.answer(other, 4, "wrong thread"));
    let second = thread.start("Friday", 11);
    let third = thread.start("For two", 12);
    let revised = thread.correct(third, "For three", 13).unwrap();
    for old in [first, second, third] {
        assert!(!thread.answer(old, 5, "stale"));
    }
    assert!(thread.answer(revised, 6, "Three"));
    assert!(!thread.answer(revised, 7, "duplicate"));
    assert!(thread.correct(third, "stale edit", 14).is_none());
    let final_turn = thread.correct(revised, "Four", 15).unwrap();
    assert_eq!(
        thread.turns()[3].state,
        TurnState::Superseded {
            answer: Some("Three".into())
        }
    );
    assert!(thread.answer(final_turn, 8, "Four"));
    assert_eq!(
        thread
            .turns()
            .iter()
            .filter(|t| matches!(t.state, TurnState::Answered(_)))
            .count(),
        1
    );
    thread.start("Unrelated", 16);
    assert_eq!(thread.turns()[4].state, TurnState::Answered("Four".into()));
}

#[test]
fn deadline_and_restart_close_pending_turns_without_reopening_them() {
    let mut thread = Thread::new(1);
    let old = thread.start("First", 10);
    assert!(!thread.expire(old, 9));
    assert!(!thread.answer(old, 10, "late"));
    assert_eq!(thread.turns()[0].state, TurnState::TimedOut);
    let second = thread.start("Second", 20);
    assert!(thread.expire(second, 21));
    let pending = thread.start("Third", 30);
    assert!(thread.interrupt(pending));
    assert!(!thread.interrupt(pending));
    assert!(!thread.answer(pending, 25, "late"));
    assert_eq!(thread.turns()[2].state, TurnState::Interrupted);
    let next = thread.start("Next", 40);
    assert!(thread.answer(next, 31, "ok"));
    assert!(!thread.interrupt(next));
}

#[test]
fn one_answer_covers_every_request_that_joined_and_a_correction_keeps_the_others() {
    let mut thread = Thread::new(1);
    let dinner = thread.queue("Book dinner", 10);
    let music = thread.queue("Play music", 10);
    let day = thread.queue("On Friday", 10);
    let count = thread.queue("For two", 10);
    assert!(thread.join(count, day) && thread.join(day, dinner));
    assert!(!thread.join(music, day) && !thread.join(dinner, dinner));
    // Each can go elsewhere or open a turn by itself, and the others stay together.
    assert!(thread.join(day, music) && thread.join(day, dinner));
    assert!(thread.reopen(day) && !thread.reopen(day));
    assert_eq!(thread.request(day), "On Friday");
    assert_eq!(thread.request(dinner), "Book dinner\nFor two");
    assert!(thread.join(day, dinner));
    assert_eq!(thread.request(dinner), "Book dinner\nOn Friday\nFor two");
    assert_eq!(thread.opener(count), dinner);
    assert!(thread.reword(day, "On Monday"));

    // The time counts from the start of the work, and the answers are independent.
    assert!(thread.begin(dinner, 100));
    assert!(!thread.answer(count, 50, "a request that joined has no answer of its own"));
    assert!(thread.answer(dinner, 50, "Booked"));
    assert!(thread.is_pending(music));
    assert!(!thread.reword(day, "too late") && !thread.begin(dinner, 200));

    let fixed = thread.correct(count, "For three", 200).unwrap();
    assert_eq!(thread.request(fixed), "Book dinner\nOn Monday\nFor three");
    let old = TurnState::Superseded {
        answer: Some("Booked".into()),
    };
    assert_eq!(thread.turns()[count.index()].state, old);
    assert!(!thread.answer(dinner, 60, "stale"));
    assert!(thread.answer(fixed, 60, "Booked for three"));
}

#[test]
fn restore_checks_the_owner_and_place_each_time() {
    let mut drafts = Drafts::default();
    let chat = Place::Conversation(7);
    let goal = Place::Goal(7);
    drafts.sign_in(1);
    for (place, text) in [(chat, "hello"), (goal, "note")] {
        assert!(drafts.save(
            1,
            place,
            Draft {
                text: text.into(),
                position: 3,
                version: 2
            }
        ));
    }
    assert_eq!(
        drafts
            .restore(chat, |a, p| a == 1 && p == chat)
            .unwrap()
            .text,
        "hello"
    );
    assert!(drafts.restore(chat, |_, _| false).is_none());
    drafts.deny_token();
    assert!(drafts.restore(goal, |_, _| true).is_none());
    drafts.sign_in(1);
    let draft = drafts.restore(goal, |_, _| true).unwrap();
    assert_eq!(
        (&*draft.text, draft.position, draft.version),
        ("note", 3, 2)
    );
    drafts.deny_token();
    drafts.sign_in(2);
    assert!(drafts.restore(goal, |_, _| true).is_none());
    assert!(!drafts.save(
        1,
        goal,
        Draft {
            text: "old".into(),
            position: 0,
            version: 1
        }
    ));
    drafts.sign_in(1);
    assert!(drafts.restore(chat, |_, _| true).is_none());
    drafts.save(
        1,
        chat,
        Draft {
            text: "new".into(),
            position: 1,
            version: 3,
        },
    );
    drafts.logout();
    drafts.sign_in(1);
    assert!(drafts.restore(chat, |_, _| true).is_none());
}

#[test]
fn silent_reports_remain_once_and_each_alert_gets_a_fresh_decision() {
    let mut thread = Thread::new(1);
    let morning = Promise { id: 1, due: 10 };
    assert!(!thread.record(morning, 9, "early", false));
    assert!(thread.record(morning, 10, "unchanged", false));
    assert!(!thread.record(morning, 12, "duplicate", true));
    assert_eq!(thread.reports().len(), 1);
    assert_eq!(thread.reports()[&morning].text, "unchanged");
    assert!(thread.take_alert(morning, |_| true).is_none());
    let next = Promise { id: 1, due: 20 };
    let another = Promise { id: 2, due: 20 };
    for key in [next, another] {
        assert!(thread.record(key, 20, "unchanged", true));
    }
    assert_eq!(
        thread.take_alert(next, |key| key == next),
        Some("unchanged")
    );
    assert!(thread.take_alert(next, |_| true).is_none());
    assert!(thread.take_alert(another, |_| false).is_none());
    assert!(thread.take_alert(another, |_| true).is_none());
    assert_eq!(thread.reports().len(), 3);
}
