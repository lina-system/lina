//! System prompt assembly and cacheable request headers.

use std::path::Path;

use chrono::{Days, NaiveDate};

use crate::memory::briefing::{self, Briefing};
use crate::world::others::Other;

const BASE: [&str; 3] = [
    include_str!("../../../../agents/prompts/base/how-lina-works.md"),
    include_str!("../../../../agents/prompts/base/talking-to-the-person.md"),
    include_str!("../../../../agents/prompts/base/cards-and-questions.md"),
];

/// Ceiling on the combined length of agents/prompts/base/*.md.
#[cfg(test)]
const BASE_CHARS: usize = 19_970;

const GOAL: &str = include_str!("../../goals/session.md");

const OTHERS: &str = "The other LINA agents, with the id the tools take for each:";

pub fn system(
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
    briefing: &Briefing,
    others: &[Other],
) -> String {
    system_with_briefing(
        agent,
        display_name,
        specialty,
        persona,
        briefing,
        others,
        briefing::Place::default(),
    )
}

pub fn system_with_briefing(
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
    briefing: &Briefing,
    others: &[Other],
    place: briefing::Place,
) -> String {
    assemble(
        BASE,
        agent,
        display_name,
        specialty,
        persona,
        briefing,
        others,
        place,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "shares prompt assembly across conversation, briefing placement, and goal turns"
)]
fn assemble(
    base: [&str; 3],
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
    briefing: &Briefing,
    others: &[Other],
    place: briefing::Place,
) -> String {
    let name = if display_name.is_empty() {
        agent
    } else {
        display_name
    };
    let domain = if specialty.is_empty() {
        String::new()
    } else {
        format!("\nYour domain: {specialty}")
    };
    let identity = format!("You are {name}, a LINA agent.{domain}");
    let others = listed(others);
    let agent_parts = [identity.as_str(), others.as_str(), persona.trim()];
    let base = base.iter().map(|p| p.trim());
    let sections = briefing.sections();
    match place {
        briefing::Place::Before => base
            .chain(sections)
            .chain(agent_parts)
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        briefing::Place::After => base
            .chain(agent_parts)
            .chain(sections)
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        briefing::Place::None => base
            .chain(agent_parts)
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

pub fn goal_system(
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
    briefing: &Briefing,
    others: &[Other],
) -> String {
    // Only a conversation has the owner message that remember requires.
    let [how, talking, cards] = BASE;
    let goal_rules = talking
        .lines()
        .filter(|line| !line.starts_with("- report-16:") && !line.starts_with("- know-6:"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}\n\n{}",
        assemble(
            [how, &goal_rules, cards],
            agent,
            display_name,
            specialty,
            persona,
            briefing,
            others,
            briefing::Place::default(),
        ),
        GOAL.trim()
    )
}

fn listed(others: &[Other]) -> String {
    if others.is_empty() {
        return String::new();
    }
    let lines = others.iter().map(|o| {
        if o.domain.is_empty() {
            format!("- {}, id {}", o.name, o.id)
        } else {
            format!("- {}, id {}: {}", o.name, o.id, o.domain)
        }
    });
    [OTHERS.to_owned()]
        .into_iter()
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Today and next 14 days with weekdays so the model never guesses weekdays while keeping prompts day-cacheable.
pub fn calendar(today: NaiveDate, timezone: &str) -> String {
    let next = (1..=14)
        .map(|d| (today + Days::new(d)).format("%a %Y-%m-%d").to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Today is {} ({timezone}).\nThe next 14 days: {next}.",
        today.format("%A %Y-%m-%d")
    )
}

pub fn setup(model: &str, effort: &str, person: Option<&str>) -> String {
    let line = format!("Model: {model}. Reasoning effort: {effort}.");
    person.map_or(line.clone(), |name| format!("{line} The person: {name}."))
}

pub fn inbox(folder: &Path) -> String {
    format!(
        "The Desk's inbox, where the person leaves files for the agents, is the folder {}.",
        folder.display()
    )
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use chrono::NaiveDate;

    use super::{BASE, BASE_CHARS, calendar, goal_system, setup, system};
    use crate::memory::briefing::Briefing;
    use crate::world::others::Other;

    fn other(id: &str, name: &str, domain: &str) -> Other {
        Other { id: id.to_owned(), name: name.to_owned(), domain: domain.to_owned() }
    }

    #[test]
    fn names_each_other_agent_between_who_the_agent_is_and_its_persona() {
        let b = Briefing::default();
        let others = [other("b", "Beta", "Handles deliveries."), other("d", "d", "")];
        for build in [system, goal_system] {
            let alone = build("a", "Alpha", "Keeps the calendar.", "Alpha answers warmly.", &b, &[]);
            let listed = build("a", "Alpha", "Keeps the calendar.", "Alpha answers warmly.", &b, &others);
            assert_eq!(listed, alone.replace(
                "Your domain: Keeps the calendar.\n\nAlpha answers warmly.",
                "Your domain: Keeps the calendar.\n\nThe other LINA agents, with the id the tools take for each:\n\
                 - Beta, id b: Handles deliveries.\n- d, id d\n\nAlpha answers warmly.",
            ));
        }
    }

    #[test]
    fn no_prompt_holds_a_placeholder_or_a_slot() {
        let b = Briefing::default();
        for build in [system, goal_system] {
            let prompt = build("a", "Alpha", "Keeps the calendar.", "Alpha answers warmly.", &b, &[]);
            assert!(!prompt.contains(['{', '}']), "a placeholder in braces");
            for slot in ["# Persona", "# Fixed rules", "# Live context"] { assert!(!prompt.contains(slot), "{slot}"); }
        }
    }

    #[test]
    fn the_base_texts_stay_within_their_size() {
        let base = BASE.map(str::trim).join("\n\n");
        let chars = base.chars().count();
        assert!(chars <= BASE_CHARS, "the base texts take {chars} characters, over {BASE_CHARS}");
        assert!(system("a", "", "", "", &Briefing::default(), &[]).starts_with(&base));
    }

    #[test]
    fn asks_an_answer_from_a_page_or_a_search_to_link_its_source() {
        let prompt = system("a", "Alpha", "", "", &Briefing::default(), &[]);
        assert!(prompt.contains("name that page or result and link its address as [name](url)"),
            "no rule to link the page or the search result an answer comes from");
    }

    #[test]
    fn tells_an_answer_how_to_handle_contested_versions() {
        let prompt = system("a", "Alpha", "", "", &Briefing::default(), &[]);
        assert!(prompt.contains("When a fact has two contested versions, state both versions, name the one you trust with the reason, and open no to-do for the disagreement."),
            "no rule for contested versions");
    }

    #[test]
    fn conversation_keeps_remember_rules_and_goal_omits_them() {
        let b = Briefing::default();
        let others = [other("b", "Beta", "Handles deliveries.")];
        let chat = system("a", "Alpha", "Keeps the calendar.", "Alpha answers warmly.", &b, &others);
        for rule in ["report-16", "know-6"] {
            assert!(chat.lines().any(|line| line.starts_with(&format!("- {rule}:")) && line.contains("`remember`")),
                "conversation prompt missing {rule}");
        }
        let goal = goal_system("a", "Alpha", "Keeps the calendar.", "Alpha answers warmly.", &b, &others);
        assert!(!goal.to_ascii_lowercase().contains("remember"), "goal prompt mentions remember");
        assert!(goal.contains("Promise follow-up only when this turn or work recorded on the goal will carry it out."));
        let expected_chat = chat
            .lines()
            .filter(|line| !line.starts_with("- report-16:") && !line.starts_with("- know-6:"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(goal, format!("{expected_chat}\n\n{}", super::GOAL.trim()));
    }

    #[test]
    fn setup_and_calendar_render_expected_lines() {
        assert_eq!(setup("claude/opus-5-5", "high", Some("Mira")), "Model: claude/opus-5-5. Reasoning effort: high. The person: Mira.");
        assert_eq!(setup("claude/opus-5-5", "high", None), "Model: claude/opus-5-5. Reasoning effort: high.");
        let today = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        assert_eq!(calendar(today, "Asia/Seoul"),
            "Today is Friday 2026-12-04 (Asia/Seoul).\nThe next 14 days: Sat 2026-12-05, Sun 2026-12-06, \
             Mon 2026-12-07, Tue 2026-12-08, Wed 2026-12-09, Thu 2026-12-10, Fri 2026-12-11, Sat 2026-12-12, \
             Sun 2026-12-13, Mon 2026-12-14, Tue 2026-12-15, Wed 2026-12-16, Thu 2026-12-17, Fri 2026-12-18.");
    }

    #[test]
    fn base_texts_have_no_duplicate_rule_sentences_and_leave_headroom() {
        let base = BASE.map(str::trim).join("\n\n");
        let chars = base.chars().count();
        let headroom = BASE_CHARS - chars;
        println!("base_chars={chars}/{BASE_CHARS} headroom={headroom}");
        assert!(chars < BASE_CHARS, "expected freed headroom below {BASE_CHARS}, got {chars}");
        let mut seen = std::collections::BTreeSet::new();
        for text in BASE {
            for line in text.lines().filter_map(|l| l.strip_prefix("- ")) {
                let body = match line.split_once(": ") {
                    Some((prefix, rest)) if prefix.split_once('-').is_some_and(|(k, n)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_lowercase()) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) => rest,
                    _ => line,
                };
                for raw in body.split(". ") {
                    let sentence = raw.trim().trim_end_matches('.');
                    if sentence.chars().count() < 40 {
                        continue;
                    }
                    let normalized = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
                    assert!(seen.insert(normalized.clone()), "duplicate base rule sentence: {normalized}");
                }
            }
        }
    }
}
