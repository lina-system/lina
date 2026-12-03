//! The system prompt, stable parts first so a later build can append the person's rules and the live context.

const BASE: &str = include_str!("base.md");

/// How a goal session drives its goal; the same for every agent.
const GOAL: &str = include_str!("goal.md");

pub fn system(agent: &str, display_name: &str, specialty: &str, persona: &str) -> String {
    compose(&[BASE], agent, display_name, specialty, persona)
}

/// The prompt of a goal's conversation: the base, then how to drive a goal.
pub fn goal_system(agent: &str, display_name: &str, specialty: &str, persona: &str) -> String {
    compose(&[BASE, GOAL], agent, display_name, specialty, persona)
}

fn compose(
    fixed: &[&str],
    agent: &str,
    display_name: &str,
    specialty: &str,
    persona: &str,
) -> String {
    let name = if display_name.is_empty() {
        agent
    } else {
        display_name
    };
    let mut identity = format!("You are {name}, a LINA agent.");
    if !specialty.is_empty() {
        identity += &format!("\nYour field: {specialty}");
    }
    fixed
        .iter()
        .map(|part| part.trim())
        .chain([identity.as_str(), persona.trim()])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}
