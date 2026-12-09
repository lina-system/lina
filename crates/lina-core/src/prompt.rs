//! The system prompt, stable parts first, and the head every request puts before it.

use std::path::Path;

use chrono::{Days, NaiveDate};

use crate::briefing::Briefing;

/// LINA's base texts, the one source every agent works by, in the order the prompt carries them.
const BASE: [&str; 3] = [
    include_str!("../../../library/base/how-lina-works.md"),
    include_str!("../../../library/base/talking-to-the-person.md"),
    include_str!("../../../library/base/cards-and-questions.md"),
];

/// The most characters the base texts may take in the prompt. A change that raises it says in its pull request what the
/// added text is for (library/TABLE.md, The base text).
#[cfg(test)]
const BASE_CHARS: usize = 14_202;

/// How a goal session drives its goal; the same for every agent.
const GOAL: &str = include_str!("goal.md");

/// The base texts, then the briefing, then who the agent is, then its persona.
pub fn system(
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
    briefing: &Briefing,
) -> String {
    let name = if display_name.is_empty() {
        agent
    } else {
        display_name
    };
    let mut identity = format!("You are {name}, a LINA agent.");
    if !specialty.is_empty() {
        identity += &format!("\nYour domain: {specialty}");
    }
    BASE.iter()
        .map(|part| part.trim())
        .chain(briefing.sections())
        .chain([identity.as_str(), persona.trim()])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The prompt of a goal's conversation: a conversation's, then how to drive a goal.
pub fn goal_system(
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
    briefing: &Briefing,
) -> String {
    format!(
        "{}\n\n{}",
        system(agent, display_name, specialty, persona, briefing),
        GOAL.trim()
    )
}

/// Today's date in the agent's time zone with its weekday, then the next 14 days with theirs, so the model never works
/// a weekday out for itself. It changes only when the day does, which keeps a conversation's prompt cacheable.
pub fn calendar(today: NaiveDate, timezone: &str) -> String {
    let next = (1..=14)
        .map(|day| (today + Days::new(day)).format("%a %Y-%m-%d").to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Today is {} ({timezone}).\nThe next 14 days: {next}.",
        today.format("%A %Y-%m-%d")
    )
}

/// The agent's model and reasoning effort, and the person's display name when the install has one, as data the agent
/// answers from. It changes only when the setting does.
pub fn setup(model: &str, effort: &str, person: Option<&str>) -> String {
    let line = format!("Model: {model}. Reasoning effort: {effort}.");
    match person {
        Some(name) => format!("{line} The person: {name}."),
        None => line,
    }
}

/// Where the person leaves files for the agents, so the model can read one when asked. The folder is fixed for a core.
pub fn inbox(folder: &Path) -> String {
    format!(
        "The Desk's inbox, where the person leaves files for the agents, is the folder {}.",
        folder.display()
    )
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::{BASE, BASE_CHARS, calendar, goal_system, setup, system};
    use crate::briefing::Briefing;

    #[test]
    fn no_prompt_holds_a_placeholder_or_a_slot() {
        let empty = Briefing::default();
        for prompt in [
            system(
                "a",
                "Alpha",
                "Keeps the calendar.",
                "Alpha answers warmly.",
                &empty,
            ),
            goal_system(
                "a",
                "Alpha",
                "Keeps the calendar.",
                "Alpha answers warmly.",
                &empty,
            ),
        ] {
            assert!(!prompt.contains(['{', '}']), "a placeholder in braces");
            for slot in ["# Persona", "# Fixed rules", "# Live context"] {
                assert!(!prompt.contains(slot), "{slot}");
            }
        }
    }

    #[test]
    fn the_base_texts_stay_within_their_size() {
        let base = BASE.map(str::trim).join("\n\n");
        let chars = base.chars().count();
        assert!(
            chars <= BASE_CHARS,
            "the base texts take {chars} characters, over {BASE_CHARS}"
        );
        assert!(system("a", "", "", "", &Briefing::default()).starts_with(&base));
    }

    #[test]
    fn asks_an_answer_from_a_page_or_a_search_to_link_its_source() {
        let prompt = system("a", "Alpha", "", "", &Briefing::default());
        assert!(
            prompt.contains("name that page or result and link its address as [name](url)"),
            "no rule to link the page or the search result an answer comes from"
        );
    }

    #[test]
    fn names_the_model_the_effort_and_the_person() {
        assert_eq!(
            setup("claude/opus-5-5", "high", Some("Mira")),
            "Model: claude/opus-5-5. Reasoning effort: high. The person: Mira."
        );
        assert_eq!(
            setup("claude/opus-5-5", "high", None),
            "Model: claude/opus-5-5. Reasoning effort: high."
        );
    }

    #[test]
    fn names_today_and_the_next_14_days_with_their_weekdays() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        assert_eq!(
            calendar(today, "Asia/Seoul"),
            "Today is Friday 2026-12-04 (Asia/Seoul).\nThe next 14 days: Sat 2026-12-05, Sun 2026-12-06, \
             Mon 2026-12-07, Tue 2026-12-08, Wed 2026-12-09, Thu 2026-12-10, Fri 2026-12-11, Sat 2026-12-12, \
             Sun 2026-12-13, Mon 2026-12-14, Tue 2026-12-15, Wed 2026-12-16, Thu 2026-12-17, Fri 2026-12-18."
        );
    }
}
