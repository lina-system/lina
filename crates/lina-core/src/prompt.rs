//! The system prompt, stable parts first so a later build can append the person's rules and the live context.

/// LINA's base texts, the one source every agent works by, in the order the prompt carries them.
const BASE: [&str; 3] = [
    include_str!("../../../library/base/how-lina-works.md"),
    include_str!("../../../library/base/talking-to-the-person.md"),
    include_str!("../../../library/base/cards-and-questions.md"),
];

/// How a goal session drives its goal; the same for every agent.
const GOAL: &str = include_str!("goal.md");

/// The base texts, then who the agent is, then its persona.
pub fn system(agent: &str, display_name: &str, specialty: &str, persona: &str) -> String {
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
        .chain([identity.as_str(), persona.trim()])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The prompt of a goal's conversation: a conversation's, then how to drive a goal.
pub fn goal_system(agent: &str, display_name: &str, specialty: &str, persona: &str) -> String {
    format!(
        "{}\n\n{}",
        system(agent, display_name, specialty, persona),
        GOAL.trim()
    )
}
