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
