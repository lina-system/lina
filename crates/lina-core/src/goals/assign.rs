//! Bind workers to the models supplied by the caller. The engine handles retries.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::skills::frontmatter_yaml;
use crate::wire::frame::{Agent, Route};

/// The rules of a run whose lead gives parts to workers, for the lead's prompt.
pub const LEAD: &str = include_str!("../../../../agents/prompts/workers/lead.md");

const RESULT: &str = include_str!("../../../../agents/prompts/workers/result.md");

const DEFINITIONS: [&str; 2] = [
    include_str!("../../../../agents/prompts/workers/research.md"),
    include_str!("../../../../agents/prompts/workers/browser.md"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Code,
    Research,
    Browser,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Code, Self::Research, Self::Browser];

    pub fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Research => "research",
            Self::Browser => "browser",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Routes(BTreeMap<Kind, Route>);

impl Routes {
    pub fn with(mut self, kind: Kind, route: Route) -> Self {
        self.0.insert(kind, route);
        self
    }
}

#[derive(Deserialize)]
struct Front {
    name: String,
    description: String,
}

/// The agents of the kinds whose definitions the core holds itself: `research` and `browser`. The `code` agent is the
/// code kit's.
pub fn agents() -> Vec<Agent> {
    DEFINITIONS
        .iter()
        .map(|text| {
            let front =
                frontmatter_yaml(text).expect("a worker definition opens with front matter");
            let Front { name, description } = serde_norway::from_str(&front)
                .expect("a worker definition has a name and a description");
            let body = &text[text.find("\n---\n").map_or(0, |at| at + 5)..];
            Agent {
                name,
                description,
                prompt: body.trim().to_owned(),
                route: None,
            }
        })
        .collect()
}

/// Rebinding replaces the route without repeating the result format.
pub fn bind(agents: &mut [Agent], routes: &Routes) {
    let result = RESULT.trim();
    for agent in agents {
        let Some(kind) = Kind::named(&agent.name) else {
            continue;
        };
        agent.route = routes.0.get(&kind).cloned();
        if !agent.prompt.ends_with(result) {
            agent.prompt = format!("{}\n\n{result}", agent.prompt.trim_end());
        }
    }
}

/// The models the routes of `agents` name, each once: the session's `models` must hold every one.
pub fn models(agents: &[Agent]) -> Vec<&str> {
    let mut ids = Vec::new();
    for route in agents.iter().filter_map(|agent| agent.route.as_ref()) {
        for id in [Some(route.model()), route.fallback()]
            .into_iter()
            .flatten()
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str) -> Agent {
        Agent {
            name: name.to_owned(),
            description: format!("Does {name} work."),
            prompt: format!("You do {name} work."),
            route: None,
        }
    }

    fn route(model: &str, fallback: Option<&str>) -> Route {
        Route::new(model, fallback.map(str::to_owned)).unwrap()
    }

    #[test]
    fn each_kind_is_bound_to_its_own_row_and_no_other_agent_is_touched() {
        let routes = Routes::default()
            .with(Kind::Code, route("model-c", Some("model-f")))
            .with(Kind::Research, route("model-r", None));
        let mut all: Vec<Agent> = ["code", "research", "browser", "task", "checker"]
            .map(agent)
            .into();
        let before = all.clone();
        bind(&mut all, &routes);
        assert_eq!(all[0].route, Some(route("model-c", Some("model-f"))));
        assert_eq!(all[1].route, Some(route("model-r", None)));
        assert_eq!(all[2].route, None);
        assert_eq!(all[3..], before[3..]);
        assert_eq!(models(&all), ["model-c", "model-f", "model-r"]);
    }

    #[test]
    fn the_code_agent_alone_is_bound_and_keeps_its_own_words() {
        let mut only = vec![agent("code")];
        bind(
            &mut only,
            &Routes::default().with(Kind::Code, route("model-c", None)),
        );
        assert_eq!(
            (only[0].name.as_str(), only[0].description.as_str()),
            ("code", "Does code work.")
        );
        assert!(only[0].prompt.starts_with("You do code work.\n\n"));
        assert_eq!(only[0].route, Some(route("model-c", None)));
    }

    #[test]
    fn the_result_shape_is_in_a_kinds_prompt_once_however_often_it_is_bound() {
        let mut all = agents();
        all.push(agent("code"));
        let routes = Routes::default();
        bind(&mut all, &routes);
        let once = all.clone();
        bind(&mut all, &routes);
        assert_eq!(all, once);
        for agent in &all {
            assert_eq!(
                agent.prompt.matches("confidence: high or low").count(),
                1,
                "{}",
                agent.name
            );
        }
    }

    #[test]
    fn a_kinds_prompt_is_the_same_whichever_model_its_row_names() {
        let bound = |model: &str| {
            let mut all = agents();
            all.push(agent("code"));
            let row = |kind| (kind, route(model, None));
            let routes = Kind::ALL
                .map(row)
                .into_iter()
                .fold(Routes::default(), |r, (k, v)| r.with(k, v));
            bind(&mut all, &routes);
            all.into_iter().map(|a| a.prompt).collect::<Vec<_>>()
        };
        let unbound = {
            let mut all = agents();
            all.push(agent("code"));
            bind(&mut all, &Routes::default());
            all.into_iter().map(|a| a.prompt).collect::<Vec<_>>()
        };
        assert_eq!(bound("model-a"), bound("model-b"));
        assert_eq!(bound("model-a"), unbound);
    }

    #[test]
    fn a_row_taken_away_puts_the_kind_back_on_the_sessions_model() {
        let mut all = vec![agent("research")];
        bind(
            &mut all,
            &Routes::default().with(Kind::Research, route("model-r", Some("model-f"))),
        );
        bind(&mut all, &Routes::default());
        assert_eq!(all[0].route, None);
        assert!(models(&all).is_empty());
    }

    #[test]
    fn the_cores_own_definitions_are_research_and_browser_with_their_words() {
        let all = agents();
        assert_eq!(
            all.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["research", "browser"]
        );
        for agent in &all {
            assert!(Kind::named(&agent.name).is_some());
            assert!(
                !agent.description.is_empty() && agent.prompt.starts_with("You do one"),
                "{agent:?}"
            );
            assert!(!agent.prompt.contains("---"), "{agent:?}");
        }
    }

    #[test]
    fn a_route_names_a_model_and_a_fallback_that_is_another_model() {
        use crate::wire::frame::RouteError;
        assert_eq!(Route::new("", None), Err(RouteError::NoModel));
        assert_eq!(
            Route::new("m", Some(String::new())),
            Err(RouteError::NoModel)
        );
        assert_eq!(
            Route::new("m", Some("m".into())),
            Err(RouteError::SameFallback("m".into()))
        );
        assert!(serde_json::from_str::<Route>(r#"{"model":"m","fallback":"m"}"#).is_err());
        let bound = Agent {
            route: Some(route("m", Some("f"))),
            ..agent("code")
        };
        assert_eq!(
            serde_json::to_value(&bound).unwrap()["route"],
            serde_json::json!({"model": "m", "fallback": "f"})
        );
        assert!(
            serde_json::to_value(agent("code"))
                .unwrap()
                .get("route")
                .is_none()
        );
    }
}
