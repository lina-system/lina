//! Habits from repeated work corrections (lina#2573): what makes one, how far it reaches, what ends it, and who sees it.

use std::time::Duration;

use lina_core::memory::briefing::{self, Briefing};
use lina_core::memory::habits::{self, Habit};
use lina_core::store::{AgentId, Store};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const KEEP: &str = "SELECT outcome, habit FROM memory.keep_habit($1, $2)";
/// What withdraws a message: `$1` is its uid.
const WITHDRAWALS: [&str; 3] = [
    "UPDATE talk.messages SET forgotten_at = now() WHERE uid = $1",
    "DELETE FROM talk.messages WHERE uid = $1",
    "UPDATE talk.messages SET content = 'Never mind.' WHERE uid = $1",
];
const RULES: &str = "SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY rule_id), '[]') FROM memory.standing_rules AS r";

struct World {
    db: support::Database,
    owner: Client,
    a: Client,
    conversation: Uuid,
}

impl World {
    async fn new(name: &str) -> Self {
        let (db, owner) = open_owner(name).await;
        exec(
            &owner,
            "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'm'), ('b', 'm')",
        )
        .await;
        let conversation = Uuid::new_v4();
        run(
            &owner,
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'a', 'app', 'x')",
            &[&conversation],
        )
        .await;
        let a = agent(&db, "a").await;
        Self {
            db,
            owner,
            a,
            conversation,
        }
    }

    /// A message of the person and the agent's work correction from it. `n` orders them in time.
    async fn correction(&self, n: i32, said: &str, reach: serde_json::Value) -> Uuid {
        let (uid, turn, id) = (format!("a:{n}"), Uuid::new_v4(), Uuid::new_v4());
        run(
            &self.owner,
            "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
             VALUES ($1, $2, 'a', 'complete', 'm', 'low')",
            &[&turn, &self.conversation],
        )
        .await;
        let native = serde_json::json!({"input": {"parts": [{"type": "text", "text": said}]}});
        run(
            &self.owner,
            "INSERT INTO talk.messages (uid, source, conversation_id, turn_id, agent_id, role, speaker, grade, scope, content, content_sha256, native, ts)
             VALUES ($1, 'agent', $2, $3, 'a', 'user', 'owner', 'owner', 'agent', $4, 'x', $5, now())",
            &[&uid, &self.conversation.to_string(), &turn, &said, &native],
        )
        .await;
        run(
            &self.a,
            "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, at)
             VALUES ($1, 'a', $2, $3, $4, 'work', jsonb_build_object('reach', $5::jsonb), '2026-12-01'::timestamptz + make_interval(days => $6))",
            &[&id, &self.conversation, &uid, &said, &reach, &n],
        )
        .await;
        id
    }

    async fn keep(&self, correction: Uuid, earlier: Uuid) -> (String, Option<Uuid>) {
        r2(&self.a, KEEP, &[&correction, &earlier]).await
    }

    async fn kept(&self, correction: Uuid, earlier: Uuid) -> Uuid {
        let (outcome, habit) = self.keep(correction, earlier).await;
        assert_eq!(outcome, "kept");
        habit.unwrap()
    }

    async fn refused(&self, correction: Uuid, earlier: Uuid, outcome: &str) {
        assert_eq!(
            self.keep(correction, earlier).await,
            (outcome.to_owned(), None)
        );
    }

    /// Refused as one general and one recipient-dependent side, whichever is the newer.
    async fn opposed(&self, one: Uuid, other: Uuid) {
        self.refused(one, other, "other_reach").await;
        self.refused(other, one, "other_reach").await;
    }

    /// Ends when the connection with this pid waits for a lock.
    async fn waiting(&self, pid: i32) {
        let waits = "SELECT coalesce((SELECT wait_event_type = 'Lock' FROM pg_stat_activity WHERE pid = $1), false)";
        while !one::<bool>(&self.owner, waits, &[&pid]).await {}
    }

    async fn store(&self) -> (Store, AgentId) {
        let store = Store::connect(&self.db.app_dsn(), 2).await.unwrap();
        (store, AgentId::new("a"))
    }

    async fn active(&self) -> Vec<Habit> {
        let (store, a) = self.store().await;
        store
            .scoped(&a, async |tx| habits::active(tx).await)
            .await
            .unwrap()
    }

    async fn end(&self, habit: Uuid) -> bool {
        let (store, a) = self.store().await;
        store
            .scoped(&a, async |tx| habits::end(tx, habit, "a:end").await)
            .await
            .unwrap()
    }

    async fn briefing(&self, goal: Option<Uuid>) -> String {
        let (store, a) = self.store().await;
        let shown: Briefing = store
            .scoped(&a, async |tx| match goal {
                Some(goal) => briefing::render_for_goal(tx, &a, goal).await,
                None => briefing::render(tx, &a).await,
            })
            .await
            .unwrap();
        shown.sections().join("\n\n")
    }

    async fn rule(&self, statement: &str) {
        run(
            &self.owner,
            "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
             VALUES (gen_random_uuid(), 1, 'conduct', 'agent', 'agent:a', $1, 'old', '2026-11-01', 'agent:a', 'active')",
            &[&statement],
        )
        .await;
    }
}

fn any() -> serde_json::Value {
    serde_json::json!({})
}
fn to(recipient: &str) -> serde_json::Value {
    serde_json::json!({"recipient": recipient})
}
fn dependent() -> serde_json::Value {
    serde_json::json!({"kind": "recipient"})
}
fn told(kind: &str, recipient: &str) -> serde_json::Value {
    serde_json::json!({"kind": kind, "recipient": recipient})
}
fn made(kind: &str, recipient: &str, goal: Uuid) -> serde_json::Value {
    serde_json::json!({"kind": kind, "recipient": recipient, "goal": goal})
}
fn ids(habit: &Habit) -> Vec<Uuid> {
    habit.sources.iter().map(|s| s.id).collect()
}

#[tokio::test]
async fn a_second_correction_keeps_one_habit_that_names_both_and_leaves_the_fixed_rules_alone() {
    let w = World::new("habit_second").await;
    w.rule("Keep numbers exact.").await;
    let rules: serde_json::Value = one(&w.owner, RULES, &[]).await;
    let first = w.correction(1, "Put the total first.", any()).await;
    w.refused(first, first, "same_message").await;
    assert!(w.active().await.is_empty());

    let second = w.correction(2, "The total goes first.", any()).await;
    let habit = w.kept(second, first).await;
    assert_eq!(w.kept(second, first).await, habit, "a call run again");
    let active = w.active().await;
    assert_eq!(active.len(), 1);
    assert_eq!(
        (active[0].id, ids(&active[0])),
        (habit, vec![second, first])
    );
    assert_eq!(one::<serde_json::Value>(&w.owner, RULES, &[]).await, rules);
}

#[tokio::test]
async fn two_corrections_stored_at_the_same_time_keep_one_habit() {
    let w = World::new("habit_same_time").await;
    let first = w.correction(1, "Put the total first.", any()).await;
    let second = w.correction(2, "The total goes first.", any()).await;
    let third = w.correction(3, "Total first, please.", any()).await;
    let other = agent(&w.db, "a").await;
    let pid: i32 = one(&other, "SELECT pg_backend_pid()", &[]).await;

    exec(&w.a, "BEGIN").await;
    let habit = w.kept(second, first).await;
    // The other call must be waiting on the open one before that one ends.
    let release = async {
        w.waiting(pid).await;
        exec(&w.a, "COMMIT").await;
    };
    let (kept, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            async { r2::<String, Option<Uuid>>(&other, KEEP, &[&third, &first]).await },
            release
        )
    })
    .await
    .expect("the second call waits for the first and then ends");
    assert_eq!(kept, ("kept".to_owned(), Some(habit)));
    assert_eq!(
        count_of(&w.owner, "SELECT count(*) FROM memory.habits", &[]).await,
        1
    );
    assert_eq!(ids(&w.active().await[0]), [third, second, first]);
}

#[tokio::test]
async fn a_habit_keeps_the_narrower_reach_of_its_corrections() {
    let w = World::new("habit_reach").await;
    // One correction names the recipient and the other does not say.
    let silent = w.correction(1, "Shorter, please.", any()).await;
    let mina = w.correction(2, "Shorter again.", to("Mina")).await;
    w.kept(mina, silent).await;
    let jun = w.correction(3, "This one shorter too.", to("Juno")).await;
    w.refused(jun, silent, "other_recipient").await;
    let same = w.correction(4, "Shorter for her.", to(" mina ")).await;
    w.kept(same, mina).await;
    let active = w.active().await;
    assert_eq!(active.len(), 1);
    assert_eq!(ids(&active[0]), [same, mina, silent]);
    assert!(
        active[0]
            .recipient
            .as_deref()
            .unwrap()
            .trim()
            .eq_ignore_ascii_case("mina")
    );

    // Both were made in one goal, and nothing says the change is wanted outside it.
    let (goal, elsewhere) = (Uuid::new_v4(), Uuid::new_v4());
    let in_goal = serde_json::json!({"goal": goal});
    let fourth = w
        .correction(5, "Sources at the end.", in_goal.clone())
        .await;
    let fifth = w
        .correction(6, "Move the sources to the end.", in_goal)
        .await;
    w.kept(fifth, fourth).await;
    let words = "Move the sources to the end.";
    assert!(w.briefing(Some(goal)).await.contains(words));
    assert!(!w.briefing(Some(elsewhere)).await.contains(words));
    assert!(!w.briefing(None).await.contains(words));
    // The person asks for it outside the goal as well.
    let sixth = w.correction(7, "Sources at the end here too.", any()).await;
    w.kept(sixth, fifth).await;
    assert!(
        w.briefing(None)
            .await
            .contains("Sources at the end here too.")
    );
}

#[tokio::test]
async fn a_general_habit_from_two_recipients_holds_for_a_third_and_in_another_goal() {
    let w = World::new("habit_general").await;
    let (goal, elsewhere) = (Uuid::new_v4(), Uuid::new_v4());
    let mina = made("general", "Mina", goal);
    let first = w.correction(1, "Date first in the file name.", mina).await;
    let juno = made("general", "Juno", goal);
    let second = w.correction(2, "The date goes first.", juno).await;
    let habit = w.kept(second, first).await;
    let active = w.active().await;
    assert_eq!(ids(&active[0]), [second, first]);
    assert!(active[0].general);
    assert_eq!((&active[0].recipient, active[0].goal), (&None, None));
    let line = "- For every recipient: \"The date goes first.\"; \"Date first in the file name.\"";
    for place in [Some(goal), Some(elsewhere), None] {
        let shown = w.briefing(place).await;
        assert!(shown.contains(line), "{place:?}: {shown}");
    }

    // A third recipient's correction joins only when it is general as well.
    let unclear = w.correction(3, "Date first here.", to("Sena")).await;
    w.refused(unclear, first, "other_recipient").await;
    let sena = made("general", "Sena", elsewhere);
    let third = w.correction(4, "Date first, please.", sena).await;
    assert_eq!(w.kept(third, first).await, habit);
    let active = w.active().await;
    assert_eq!(ids(&active[0]), [third, second, first]);
    assert!(active[0].general);
}

#[tokio::test]
async fn a_recipient_dependent_habit_stays_with_its_recipient_and_goal() {
    let w = World::new("habit_dependent").await;
    let (goal, elsewhere) = (Uuid::new_v4(), Uuid::new_v4());
    let mina = made("recipient", "Mina", goal);
    let first = w.correction(1, "Warmer, please.", mina.clone()).await;
    let second = w.correction(2, "Warmer again.", mina).await;
    w.kept(second, first).await;
    for (n, kind) in [(3, "recipient"), (4, "general")] {
        let juno = w.correction(n, "Warmer.", made(kind, "Juno", goal)).await;
        w.refused(juno, first, "other_recipient").await;
    }
    let active = w.active().await;
    assert_eq!(ids(&active[0]), [second, first]);
    assert!(!active[0].general);
    let line = "- For Mina, in this goal: \"Warmer again.\"";
    assert!(w.briefing(Some(goal)).await.contains(line));
    assert!(!w.briefing(Some(elsewhere)).await.contains("Warmer again."));
}

#[tokio::test]
async fn a_dependent_habit_is_not_widened_by_general_corrections_for_the_same_recipient() {
    let w = World::new("habit_not_widened").await;
    let first = w
        .correction(1, "Warmer, please.", told("recipient", "Mina"))
        .await;
    let second = w
        .correction(2, "Warmer again.", told("recipient", "Mina"))
        .await;
    let warm = w.kept(second, first).await;
    let line = "- For Mina: \"Warmer again.\"; \"Warmer, please.\"";
    let mut general = Vec::new();
    for n in [3, 4] {
        let next = w
            .correction(n, "Always warmer.", told("general", "Mina"))
            .await;
        w.opposed(next, first).await;
        let active = w.active().await;
        assert_eq!(active.len(), 1);
        assert_eq!((active[0].id, active[0].general), (warm, false));
        assert_eq!(ids(&active[0]), [second, first]);
        let shown = w.briefing(None).await;
        assert!(shown.contains(line) && !shown.contains("For every recipient"));
        general.push(next);
    }

    // The two general ones make their own habit, and the two habits stay apart.
    let every = w.kept(general[1], general[0]).await;
    w.opposed(general[1], second).await;
    let active = w.active().await;
    let live: Vec<_> = active.iter().map(|h| (h.id, h.general)).collect();
    assert_eq!(live, [(every, true), (warm, false)]);
    let shown = w.briefing(None).await;
    assert!(shown.contains(line), "{shown}");
    assert!(shown.contains("- For every recipient: \"Always warmer.\"; \"Always warmer.\""));
}

#[tokio::test]
async fn a_nameless_dependent_habit_stays_hidden_beside_general_corrections() {
    let w = World::new("habit_stays_hidden").await;
    let first = w.correction(1, "Warmer, please.", dependent()).await;
    let second = w.correction(2, "Warmer again.", dependent()).await;
    assert_eq!(w.keep(second, first).await.0, "recipient_missing");
    let general = serde_json::json!({"kind": "general"});
    let third = w.correction(3, "Always warmer.", general.clone()).await;
    w.opposed(third, first).await;
    let fourth = w.correction(4, "Warmer, always.", general).await;
    w.opposed(fourth, first).await;
    w.kept(fourth, third).await;
    w.opposed(fourth, second).await;
    let shown = w.briefing(None).await;
    assert!(shown.contains("- For every recipient: \"Warmer, always.\"; \"Always warmer.\""));
    assert!(!shown.contains("Warmer again.") && !shown.contains("Warmer, please."));
}

#[tokio::test]
async fn a_partly_general_habit_does_not_join_a_dependent_one() {
    let w = World::new("habit_partly_general").await;
    // Neither habit is general, but one more general correction would make them so together.
    let mut habits = Vec::new();
    for (n, kind) in [(1, "general"), (3, "recipient")] {
        let first = w.correction(n, "Shorter.", told(kind, "Mina")).await;
        let second = w.correction(n + 1, "Shorter again.", to("Mina")).await;
        habits.push((w.kept(second, first).await, second));
    }
    w.opposed(habits[0].1, habits[1].1).await;
    let more = w
        .correction(5, "Always shorter.", told("general", "Mina"))
        .await;
    assert_eq!(w.kept(more, habits[0].1).await, habits[0].0);
    let active = w.active().await;
    let live: Vec<_> = active.iter().map(|h| (h.id, h.general)).collect();
    assert_eq!(live, [(habits[0].0, true), (habits[1].0, false)]);
}

#[tokio::test]
async fn one_source_of_unknown_reach_keeps_the_narrower_reach_and_refuses_a_second_recipient() {
    let w = World::new("habit_unknown").await;
    let (goal, elsewhere) = (Uuid::new_v4(), Uuid::new_v4());
    let known = made("general", "Mina", goal);
    // The agent said that it cannot tell, or said nothing.
    let silent = serde_json::json!({"recipient": "Mina", "goal": goal});
    for (n, unknown) in [(0, made("unknown", "Mina", goal)), (3, silent)] {
        let words = format!("Shorter titles, take {n}.");
        let first = w.correction(n + 1, "Shorter titles.", known.clone()).await;
        let second = w.correction(n + 2, &words, unknown).await;
        let habit = w.kept(second, first).await;
        let juno = made("general", "Juno", goal);
        let other = w.correction(n + 3, "Shorter titles.", juno).await;
        w.refused(other, first, "other_recipient").await;
        let active = w.active().await;
        let kept = active.iter().find(|h| h.id == habit).unwrap();
        assert!(!kept.general);
        assert_eq!(kept.recipient.as_deref(), Some("Mina"));
        assert!(w.briefing(Some(goal)).await.contains(&words));
        assert!(!w.briefing(Some(elsewhere)).await.contains(&words));
    }
}

#[tokio::test]
async fn a_general_habit_stays_general_when_a_narrower_correction_joins() {
    let w = World::new("habit_general_stays").await;
    let (goal, elsewhere) = (Uuid::new_v4(), Uuid::new_v4());
    let first = w
        .correction(1, "Date first.", made("general", "Mina", goal))
        .await;
    let second = w
        .correction(2, "The date first.", made("general", "Mina", goal))
        .await;
    let habit = w.kept(second, first).await;
    let silent = w.correction(3, "Date first again.", to("Mina")).await;
    assert_eq!(w.kept(silent, second).await, habit);
    let active = w.active().await;
    assert_eq!(ids(&active[0]), [silent, second, first]);
    assert!(active[0].general, "two general sources still stand");
    let line = "- For every recipient: \"Date first again.\"";
    assert!(w.briefing(Some(elsewhere)).await.contains(line));
    // What is shown as general also takes a general correction for someone else.
    let juno = w
        .correction(
            4,
            "Date first here too.",
            made("general", "Juno", elsewhere),
        )
        .await;
    assert_eq!(w.kept(juno, first).await, habit);
}

#[tokio::test]
async fn a_recipient_dependent_habit_without_a_name_is_listed_and_shown_nowhere() {
    let w = World::new("habit_unnamed").await;
    let goal = Uuid::new_v4();
    let first = w.correction(1, "Warmer, please.", dependent()).await;
    let second = w.correction(2, "Warmer again.", any()).await;
    let (outcome, habit) = w.keep(second, first).await;
    assert_eq!(outcome, "recipient_missing");
    let active = w.active().await;
    assert_eq!(
        (Some(active[0].id), ids(&active[0])),
        (habit, vec![second, first])
    );
    assert!(active[0].recipient_missing);
    for place in [None, Some(goal)] {
        let shown = w.briefing(place).await;
        assert!(!shown.contains(habits::HEADING), "shown to all: {shown}");
    }

    let third = w.correction(3, "Warmer for Mina.", to("Mina")).await;
    assert_eq!(Some(w.kept(third, first).await), habit);
    let line = "- For Mina: \"Warmer for Mina.\"; \"Warmer again.\"";
    assert!(w.briefing(None).await.contains(line));
}

#[tokio::test]
async fn a_habit_of_unknown_reach_is_marked_and_quotes_only_the_persons_own_words() {
    let w = World::new("habit_unclear").await;
    let said = "> The whole story from the start.\nShorter, please.";
    let first = w
        .correction(1, said, serde_json::json!({"kind": "unknown"}))
        .await;
    let second = w.correction(2, "Shorter again.", any()).await;
    w.kept(second, first).await;
    let line = "- Reach unclear: \"Shorter again.\"; \"Shorter, please.\"";
    for place in [None, Some(Uuid::new_v4())] {
        let shown = w.briefing(place).await;
        assert!(shown.contains(line), "unmarked: {shown}");
    }
}

#[tokio::test]
async fn two_live_habits_for_the_same_change_become_the_older_one() {
    let w = World::new("habit_merge").await;
    let mut habits = Vec::new();
    for (n, reach) in [(1, any()), (3, any()), (5, to("Mina")), (7, to("Juno"))] {
        let first = w.correction(n, "Put the total first.", reach.clone()).await;
        let second = w.correction(n + 1, "The total goes first.", reach).await;
        habits.push((w.kept(second, first).await, first, second));
    }
    let [older, younger, mina, juno] = habits[..] else {
        panic!("four habits")
    };
    // Habits of different recipients stay apart.
    w.refused(juno.2, mina.1, "other_recipient").await;
    assert_eq!(w.active().await.len(), 4);

    assert_eq!(
        w.keep(younger.2, older.1).await,
        ("kept".to_owned(), Some(older.0))
    );
    let active = w.active().await;
    assert_eq!(active.len(), 3);
    let one = active.iter().find(|h| h.id == older.0).unwrap();
    assert_eq!(ids(one), [younger.2, younger.1, older.2, older.1]);
    // One objection ends the change.
    assert!(w.end(older.0).await);
    let left: Vec<Uuid> = w.active().await.iter().map(|h| h.id).collect();
    assert_eq!(left, [juno.0, mina.0]);
}

#[tokio::test]
async fn the_section_counts_the_habits_that_do_not_fit() {
    let w = World::new("habit_section").await;
    let total = 4;
    for n in 0..total {
        let said = format!("Part {n} goes first{}", " and stays there".repeat(12));
        let first = w.correction(2 * n + 1, &said, any()).await;
        let second = w.correction(2 * n + 2, &said, any()).await;
        w.kept(second, first).await;
    }
    let shown = w.briefing(None).await;
    let section = shown.split(habits::HEADING).nth(1).unwrap();
    let section = section.split("\n\n").next().unwrap();
    let lines = section.lines().filter(|l| l.starts_with("- ")).count();
    let left_out = usize::try_from(total).unwrap() - lines;
    assert!(lines > 0 && left_out > 0, "{section}");
    let last = section.lines().last().unwrap();
    assert!(
        last.starts_with(&format!("{left_out} more ")),
        "not counted: {last}"
    );
}

#[tokio::test]
async fn a_habit_stands_after_the_fixed_rules_and_gives_way_to_one_that_contradicts_it() {
    let w = World::new("habit_yields").await;
    w.rule("Keep numbers exact.").await;
    let first = w
        .correction(1, "Too long. Keep every draft under a page.", any())
        .await;
    let second = w
        .correction(2, "Keep every draft under a page.", any())
        .await;
    w.kept(second, first).await;
    let shown = w.briefing(None).await;
    let at = |text: &str| {
        shown
            .find(text)
            .unwrap_or_else(|| panic!("{text} in {shown}"))
    };
    assert!(at("Keep numbers exact.") < at(habits::HEADING));
    assert!(at(habits::HEADING) < at("Keep every draft under a page."));

    let (store, a) = w.store().await;
    let fresh = async |stored: &str| {
        store
            .scoped(&a, async |tx| briefing::fresh(tx, &a, stored).await)
            .await
            .unwrap()
    };
    assert!(fresh(&shown).await);

    w.rule("Always keep every draft at least two pages.").await;
    let shown = w.briefing(None).await;
    assert!(shown.contains("at least two pages") && !shown.contains(habits::HEADING));
    let with_habit = format!(
        "{shown}\n\n{}\n- \"Keep every draft under a page.\"",
        habits::HEADING
    );
    assert!(fresh(&shown).await && !fresh(&with_habit).await);
}

#[tokio::test]
async fn one_objection_ends_a_habit_for_good_and_keeps_its_corrections() {
    let w = World::new("habit_objection").await;
    let first = w.correction(1, "Put the total first.", any()).await;
    let second = w.correction(2, "The total goes first.", any()).await;
    let habit = w.kept(second, first).await;
    assert!(w.end(habit).await && !w.end(habit).await);
    assert!(w.active().await.is_empty());
    assert_eq!(
        count_of(&w.a, "SELECT count(*) FROM memory.corrections", &[]).await,
        2
    );
    // The old corrections do not carry the change again. Two new ones do.
    let third = w.correction(4, "Total first.", any()).await;
    w.refused(third, first, "objected").await;
    assert!(w.active().await.is_empty());
    let fourth = w.correction(5, "Total first, as I said.", any()).await;
    w.kept(fourth, third).await;
    assert_eq!(ids(&w.active().await[0]), [fourth, third]);
}

#[tokio::test]
async fn a_correction_that_meets_an_ending_habit_waits_and_does_not_join_it() {
    let w = World::new("habit_ending").await;
    let first = w.correction(1, "Put the total first.", any()).await;
    let second = w.correction(2, "The total goes first.", any()).await;
    let third = w.correction(3, "Total first, please.", any()).await;
    let habit = w.kept(second, first).await;
    let other = agent(&w.db, "a").await;
    let pid: i32 = one(&other, "SELECT pg_backend_pid()", &[]).await;

    exec(&w.a, "BEGIN").await;
    assert!(one::<bool>(&w.a, "SELECT memory.end_habit($1, 'a:end')", &[&habit]).await);
    let joined = tokio::time::timeout(Duration::from_secs(30), async {
        let joining = async { r2::<String, Option<Uuid>>(&other, KEEP, &[&third, &first]).await };
        tokio::pin!(joining);
        tokio::select! {
            joined = &mut joining => panic!("did not wait: {joined:?}"),
            () = w.waiting(pid) => {}
        }
        exec(&w.a, "COMMIT").await;
        joining.await
    })
    .await
    .expect("the correction waits for the ending and then returns");
    assert_eq!(joined, ("objected".to_owned(), None));
    assert!(w.active().await.is_empty());
}

#[tokio::test]
async fn a_forgotten_deleted_or_rewritten_source_ends_a_habit_left_with_fewer_than_two() {
    for (at, change) in WITHDRAWALS.into_iter().enumerate() {
        let w = World::new(&format!("habit_forget_{at}")).await;
        let first = w.correction(1, "Shorter for Mina.", to("Mina")).await;
        let second = w.correction(2, "Shorter again.", to("Mina")).await;
        let third = w.correction(3, "Still too long.", any()).await;
        w.kept(second, first).await;
        w.kept(third, first).await;
        run(&w.owner, change, &[&"a:1"]).await;
        // Two are left, and one of them still names the recipient.
        let active = w.active().await;
        assert_eq!(ids(&active[0]), [third, second], "{change}");
        assert_eq!(active[0].recipient.as_deref(), Some("Mina"), "{change}");
        assert!(
            !one::<bool>(
                &w.a,
                "SELECT detail ? 'reach' FROM memory.corrections WHERE correction_id = $1",
                &[&first]
            )
            .await,
            "{change}"
        );

        run(&w.owner, WITHDRAWALS[0], &[&"a:3"]).await;
        assert!(w.active().await.is_empty(), "{change}");
        assert!(
            !w.briefing(None).await.contains(habits::HEADING),
            "{change}"
        );
        // The source that is left still counts when the person makes the correction again.
        let fourth = w.correction(4, "Too long.", any()).await;
        w.refused(fourth, first, "missing").await;
        w.kept(fourth, second).await;
        assert_eq!(ids(&w.active().await[0]), [fourth, second], "{change}");
    }
}

#[tokio::test]
async fn a_withdrawn_source_ends_a_habit_that_would_reach_further_without_it() {
    for (at, change) in WITHDRAWALS.into_iter().enumerate() {
        let w = World::new(&format!("habit_widen_{at}")).await;
        // Only the first one names the recipient, or says that the change depends on one. The last habit would still be
        // Mina's without it, but general corrections could then widen it.
        for (n, bound, rest) in [
            (1, to("Mina"), any()),
            (11, dependent(), any()),
            (21, told("recipient", "Mina"), to("Mina")),
        ] {
            let first = w.correction(n, "Shorter for this one.", bound).await;
            let second = w.correction(n + 1, "Shorter again.", rest.clone()).await;
            let third = w.correction(n + 2, "Still too long.", rest).await;
            let (_, habit) = w.keep(second, first).await;
            assert_eq!(w.keep(third, first).await.1, habit);
            run(&w.owner, change, &[&format!("a:{n}")]).await;
            let live: Vec<Uuid> = w.active().await.iter().map(|h| h.id).collect();
            assert!(!live.contains(&habit.unwrap()), "{change} widened {n}");
            // What is left stays recorded and may count toward a new habit.
            let again = w.kept(third, second).await;
            let active = w.active().await;
            let kept = active.iter().find(|h| h.id == again).unwrap();
            assert_eq!(ids(kept), [third, second], "{change}");
        }
        let recorded = "SELECT count(*) FROM memory.corrections";
        assert_eq!(count_of(&w.a, recorded, &[]).await, 9);
    }
}

#[tokio::test]
async fn a_habit_is_its_agents_and_its_persons_and_only_the_functions_write_it() {
    let w = World::new("habit_rls").await;
    let first = w.correction(1, "Put the total first.", any()).await;
    let second = w.correction(2, "The total goes first.", any()).await;
    let habit = w.kept(second, first).await;
    let seen =
        "SELECT (SELECT count(*) FROM memory.habits) + (SELECT count(*) FROM memory.habit_sources)";
    let end = "SELECT memory.end_habit($1, 'a:2')";
    assert_eq!(count_of(&w.a, seen, &[]).await, 3);

    let b = agent(&w.db, "b").await;
    assert_eq!(count_of(&b, seen, &[]).await, 0);
    assert_eq!(
        r2::<String, Option<Uuid>>(&b, KEEP, &[&second, &first]).await,
        ("missing".into(), None)
    );
    assert!(!one::<bool>(&b, end, &[&habit]).await);

    let person: i64 = one(
        &w.owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
        &[],
    )
    .await;
    let other = agent(&w.db, "a").await;
    let holder = format!("roster:{person}");
    run(
        &other,
        "SELECT set_config('lina.holder', $1, false)",
        &[&holder],
    )
    .await;
    assert_eq!(count_of(&other, seen, &[]).await, 0);
    let refused = other.query(KEEP, &[&second, &first]).await;
    assert_eq!(err_code(refused), SqlState::INSUFFICIENT_PRIVILEGE);
    assert!(!one::<bool>(&other, end, &[&habit]).await);

    refused! {
        &w.a, SqlState::INSUFFICIENT_PRIVILEGE =>
            "INSERT INTO memory.habits (agent_id) VALUES ('a')";
            "UPDATE memory.habits SET ended_at = now(), ended_by_uid = 'x'";
            "DELETE FROM memory.habits";
            "UPDATE memory.habit_sources SET agent_id = 'b'";
            "DELETE FROM memory.habit_sources";
            "SELECT memory.withdraw_correction('a', 'a:1')";
    }
    assert_eq!(w.active().await.len(), 1);
}
