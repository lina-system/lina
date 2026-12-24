//! World domain: agents.

pub mod agent;
pub mod assignments;
pub mod bonds;
pub mod context;
pub mod events;
pub(crate) mod folders;
pub mod friendships;
pub mod models;
pub(crate) mod others;
pub mod responsibilities;
pub mod runner;
pub mod tastes;

macro_rules! current_agent_watches {
    () => {
        "EXISTS (SELECT FROM world.person WHERE watch_agent = public.lina_current_agent())"
    };
}
pub(crate) use current_agent_watches;

/// The zone the turns of a row of `world.agents` are told the time in: the person's own once it is saved, so that a new
/// lead goes on with the person's days (lina#1634), else the agent's.
macro_rules! turn_zone {
    () => {
        "coalesce((SELECT person.timezone FROM world.person), agents.timezone)"
    };
}
pub(crate) use turn_zone;
