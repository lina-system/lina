//! The system prompt, stable parts first so a later build can append the person's rules and the live context.

const BASE: &str = include_str!("base.md");

pub fn system(agent: &str, display_name: &str, specialty: &str, persona: &str) -> String {
    let name = if display_name.is_empty() {
        agent
    } else {
        display_name
    };
    let mut identity = format!("You are {name}, a LINA agent.");
    if !specialty.is_empty() {
        identity += &format!("\nYour field: {specialty}");
    }
    [BASE.trim(), &identity, persona.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}
