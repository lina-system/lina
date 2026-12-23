//! notifications_set: turns every notification on or off when the person's newest message orders exactly that
//! (lina#1588). The model only asks for the change: the core reads the order from the stored words.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Ctx, Needs, Step, ToolErr, Tools, err, parse_args};
use crate::outgoing::{self, OutgoingError};
use crate::store::Transaction;

/// Every order the core acts on, and what it sets `notifications.enabled` to. An English one may start with "Please".
/// The list is closed: a message that says more may mean one conversation, one report or a period, and no switch
/// exists for those.
const ORDERS: &[(&str, bool)] = &[
    ("turn notifications off", false),
    ("turn off notifications", false),
    ("turn off all notifications", false),
    ("알림 꺼줘", false),
    ("알림 꺼", false),
    ("모든 알림 꺼줘", false),
    ("turn notifications on", true),
    ("turn on notifications", true),
    ("turn on all notifications", true),
    ("알림 켜줘", true),
    ("알림 켜", true),
    ("모든 알림 켜줘", true),
];

const REFUSED: &str = "Nothing was changed. The person's newest message must be only the order, typed on one of their own devices, for example \"Turn notifications off\", \"Turn notifications on\", \"알림 꺼줘\" or \"알림 켜줘\". The switch covers every notification: none exists for one conversation, one report or a period of time. Tell the person this, or that they can use the switch in Settings.";

#[derive(Deserialize)]
struct Arguments {
    enabled: bool,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "notifications_set",
        "Turn all of the person's notifications on or off. Call it only when their newest message is that order and nothing else, for example \"Turn notifications off\" or \"알림 꺼줘\"; the core checks their own words and refuses anything else. It is one switch for every notification. A request about one conversation, the time of one report or a period of time is not this order.",
        obj!({
            "enabled": {"type": "boolean", "description": "true to turn notifications on, false to turn them off"}
        }, "enabled"),
        Step::Other,
        None,
        |a| match a["enabled"].as_bool() {
            Some(true) => "notifications on".to_owned(),
            Some(false) => "notifications off".to_owned(),
            None => String::new(),
        },
        Ctx::new(needs),
        |ctx, args, _| async move {
            let Arguments { enabled } = parse_args("notifications_set", args)?;
            Ok(ctx.tx(async |tx| set(tx, &ctx, enabled).await).await)
        },
    );
}

/// What the whole message orders, or `None` when it is not one of [`ORDERS`].
fn order(words: &str) -> Option<bool> {
    let words = words.trim();
    let words = words
        .strip_suffix('.')
        .unwrap_or(words)
        .to_ascii_lowercase();
    let words = words
        .strip_prefix("please ")
        .filter(|rest| rest.starts_with("turn "))
        .unwrap_or(&words);
    ORDERS
        .iter()
        .find(|(order, _)| *order == words)
        .map(|(_, enabled)| *enabled)
}

async fn set(tx: &Transaction<'_>, ctx: &Ctx, enabled: bool) -> Result<Value, ToolErr> {
    let refused = || ToolErr::from(err(REFUSED));
    // The newest message, not the one that opened the turn: a later one may have joined it.
    let (uid, ..) = crate::talk::queries::rule_source_message(tx, ctx.turn)
        .await?
        .ok_or_else(refused)?;
    let (words, _) = crate::talk::input::owner_instruction(tx, ctx.agent.as_str(), ctx.turn, &uid)
        .await?
        .ok_or_else(refused)?;
    ensure!(order(&words) == Some(enabled), REFUSED);
    let by =
        json!({"kind": "app", "principal": crate::day::OWNER_PERSON, "device": ctx.agent.as_str()});
    match outgoing::write_notifications_enabled(tx, enabled, &by, outgoing::now_utc()).await {
        Ok(changed) => Ok(json!({"enabled": enabled, "changed": changed})),
        Err(OutgoingError::Store(e)) => Err(e.into()),
        Err(e) => Err(err(format!("Nothing was changed: {e}")).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::order;

    #[test]
    fn an_order_is_the_whole_message_and_one_of_the_list() {
        for (words, enabled) in [
            ("Turn notifications off", false),
            ("Turn off notifications.", false),
            ("  turn off all notifications\n", false),
            ("Please turn notifications off.", false),
            ("알림 꺼줘", false),
            ("알림 꺼.", false),
            ("모든 알림 꺼줘", false),
            ("Turn notifications on", true),
            ("Please turn on notifications", true),
            ("Turn on all notifications", true),
            ("알림 켜줘.", true),
            ("알림 켜", true),
            ("모든 알림 켜줘", true),
        ] {
            assert_eq!(order(words), Some(enabled), "{words:?}");
        }
        for words in [
            "",
            "Please",
            "notifications",
            // One conversation, or one report and its time.
            "Turn off notifications for this chat",
            "이 대화 알림 꺼줘",
            "Send the 10:00 report at noon",
            "Don't alert me about this report",
            "보고는 나중에 줘",
            // A period of time.
            "Turn off notifications until 6",
            "6시까지 알림 꺼줘",
            // A question, a negation, a condition.
            "Turn off notifications?",
            "알림 꺼줘?",
            "Don't turn off notifications",
            "알림 끄지 마",
            "If I turn off notifications, what happens?",
            // A quote.
            "\"Turn off notifications\"",
            "> Turn off notifications",
            "They wrote: Turn off notifications",
            // More than the order.
            "Turn off notifications. Then turn them on.",
            "Turn off notifications\nTurn on notifications",
            "Turn off notifications..",
        ] {
            assert_eq!(order(words), None, "{words:?}");
        }
    }
}
