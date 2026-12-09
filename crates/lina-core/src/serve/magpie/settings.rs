//! The model check of the work settings: magpie's models with what is left of their quota, and whether the model
//! of each runner, each mode and the fallback is usable now. Nothing is kept: a magpie that cannot be read leaves
//! the models empty and every state unknown.

use std::sync::Arc;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{Value, json};

use super::quota::{self, Account};
use super::{fetch, listed, unread};
use crate::serve::view::{stamped, tagged};
use crate::serve::{App, Refusal};
use crate::work;

const THINKING: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// A runner the settings may still name after it was removed (lina#973); it is no runner.
const REMOVED_RUNNER: &str = "omo";

/// A model magpie lists, as `<provider>/<id>`.
struct Listed {
    provider: String,
    id: String,
}

/// What the check knows of magpie: the models it lists and the accounts that can run them.
struct Magpie {
    models: Vec<Listed>,
    accounts: Vec<Account>,
    /// False when magpie could not be read, so nothing can be said of any model.
    read: bool,
}

/// The state of a model and the quota it has left.
struct Standing {
    state: &'static str,
    left: Option<f64>,
    reset: Option<f64>,
    accounts: usize,
}

pub(super) async fn models(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let revision = app
        .services
        .store
        .shared(async |transaction| work::settings_revision(transaction, None).await)
        .await
        .map_err(Refusal::store)?;
    let settings = revision
        .map(|revision| revision.settings)
        .unwrap_or_default();
    let read = async {
        let listing = fetch(&app, "/models").await?;
        Ok((listing, fetch(&app, "/magpie/quotas?kept=1").await?))
    };
    let (magpie, errors) = match read.await {
        Ok((listing, cards)) => {
            let magpie = Magpie {
                models: listed(&listing).into_iter().filter_map(model).collect(),
                accounts: quota::accounts(&cards, true),
                read: true,
            };
            (magpie, json!([]))
        }
        Err(message) => {
            let magpie = Magpie {
                models: Vec::new(),
                accounts: Vec::new(),
                read: false,
            };
            (magpie, unread(message))
        }
    };
    let worker = &settings["worker"];
    let fallback = text(&worker["models"]["fallback"]);
    let runners: Vec<Value> = worker["runners"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, spec)| {
            spec.is_object() && *name != REMOVED_RUNNER && spec["type"] != REMOVED_RUNNER
        })
        .map(|(name, spec)| {
            let fallback = text(&spec["fallback_model"]).or(fallback);
            named(
                check(name, text(&spec["model"]), fallback, worker, &magpie),
                "name",
                name,
            )
        })
        .collect();
    let modes: Vec<Value> = worker["models"]["defaults"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(mode, value)| {
            let row = check(
                &format!("{mode} 기본"),
                text(value),
                fallback,
                worker,
                &magpie,
            );
            named(row, "mode", mode)
        })
        .collect();
    let last = check("대체", fallback, None, worker, &magpie);
    let warnings: Vec<&Value> = runners
        .iter()
        .chain(&modes)
        .chain([&last])
        .map(|row| &row["warning"])
        .filter(|warning| !warning.is_null())
        .collect();
    let models: Vec<Value> = magpie
        .models
        .iter()
        .map(|model| {
            let standing = standing(model, &magpie.accounts);
            json!({
                "provider": model.provider, "id": model.id, "state": standing.state,
                "left": standing.left, "resetAt": standing.reset, "accounts": standing.accounts,
            })
        })
        .collect();
    let view = json!({
        "models": models, "runners": runners, "modes": modes, "fallback": last,
        "warnings": warnings, "errors": errors,
    });
    Ok(tagged(&headers, &stamped(view)))
}

/// The model of a listed id; an id with no provider names none.
fn model(name: &str) -> Option<Listed> {
    let (provider, id) = name.split_once('/')?;
    (!provider.is_empty()).then(|| Listed {
        provider: provider.to_owned(),
        id: id.to_owned(),
    })
}

/// `row` with one more field, which names what the row checks.
fn named(mut row: Value, field: &str, name: &str) -> Value {
    row[field] = json!(name);
    row
}

/// A model value read from the settings; a wrong type (a hand edit) reads as unset.
fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

/// The headroom of an account for a model: 100 less the highest used percent among its windows, and the earliest
/// reset among the windows at that percent. None when it has no window.
fn headroom(account: &Account) -> Option<(f64, Option<f64>)> {
    let top = account
        .windows
        .iter()
        .map(|window| window.percent)
        .reduce(f64::max)?;
    let reset = account
        .windows
        .iter()
        .filter(|window| window.percent == top)
        .filter_map(|window| window.reset)
        .reduce(f64::min);
    Some((100.0 - top, reset))
}

fn standing(model: &Listed, accounts: &[Account]) -> Standing {
    let usable: Vec<&Account> = accounts
        .iter()
        .filter(|account| account.provider == model.provider)
        .collect();
    let heads: Vec<(f64, Option<f64>)> = usable
        .iter()
        .filter_map(|account| headroom(account))
        .collect();
    // The most left wins; of equal ones, the one that resets first.
    let best = heads.iter().copied().reduce(|best, head| {
        if (head.0, -head.1.unwrap_or(f64::INFINITY)) > (best.0, -best.1.unwrap_or(f64::INFINITY)) {
            head
        } else {
            best
        }
    });
    let state = match best {
        _ if usable.is_empty() => "no_account",
        None => "unknown",
        Some((left, _)) if left > 0.0 => "ok",
        // An account with no quota data may still have room.
        Some(_) if heads.len() < usable.len() => "unknown",
        Some(_) => "out_of_quota",
    };
    Standing {
        state,
        left: best.map(|(left, _)| left.clamp(0.0, 100.0)),
        reset: best.and_then(|(_, reset)| reset),
        accounts: usable.len(),
    }
}

/// `<provider>/<id>` of a model value: an alias of the settings, or `<provider>/<id>` with an optional `:<thinking>`.
/// None when the value names no model.
fn resolve(value: &str, worker: &Value) -> Option<(String, String)> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return None;
    }
    let alias = worker["models"]["aliases"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(name, _)| name.to_lowercase() == trimmed.to_lowercase())
        .map(|(_, spec)| spec);
    if let Some(spec) = alias {
        return Some((
            text(&spec["provider"])?.to_owned(),
            text(&spec["id"])?.to_owned(),
        ));
    }
    let named = match trimmed.rsplit_once(':') {
        Some((named, thinking)) if THINKING.contains(&thinking) => named,
        _ => trimmed,
    };
    let (provider, id) = named.split_once('/')?;
    Some((provider.to_owned(), id.to_owned()))
}

/// One model value checked against magpie, with the line to show when it is not usable.
fn check(
    who: &str,
    value: Option<&str>,
    fallback: Option<&str>,
    worker: &Value,
    magpie: &Magpie,
) -> Value {
    let identity = value.and_then(|value| resolve(value, worker));
    let state = value.map(|_| match &identity {
        Some((provider, id)) if magpie.read => magpie
            .models
            .iter()
            .find(|model| model.provider == *provider && model.id == *id)
            .map_or("off", |model| standing(model, &magpie.accounts).state),
        _ => "unknown",
    });
    let usable = state.is_none_or(|state| matches!(state, "ok" | "unknown"));
    let warning = state.filter(|_| !usable).map(|state| {
        let said = match state {
            "off" => format!("{who} 모델이 꺼져 있습니다"),
            "out_of_quota" => format!("{who} 모델의 쿼터가 다 찼습니다"),
            _ => format!("{who} 모델을 쓸 계정이 없습니다"),
        };
        match (who, fallback) {
            ("대체", _) => format!("{said} · 다음 실행은 원래 모델로 갑니다"),
            (_, Some(fallback)) => format!("{said} · 다음 실행은 {fallback}로 갑니다"),
            (_, None) => format!("{said} · 대체 모델이 없습니다"),
        }
    });
    json!({
        "model": value,
        "identity": identity.map(|(provider, id)| format!("{provider}/{id}")),
        "state": state,
        "usable": usable,
        "fallback": fallback,
        "warning": warning,
    })
}

#[cfg(test)]
mod tests {
    use super::super::quota::{Account, Window};
    use super::{Listed, standing};

    fn account(percent: f64, reset: Option<f64>) -> Account {
        Account {
            provider: "openai".to_owned(),
            id: "acct".to_owned(),
            plan: "pro".to_owned(),
            windows: vec![Window {
                key: "weekly".to_owned(),
                percent,
                reset,
                short: false,
            }],
        }
    }

    #[test]
    fn standing_orders_unknown_reset_behind_known_reset_on_tie() {
        let model = Listed {
            provider: "openai".to_owned(),
            id: "gpt-5".to_owned(),
        };
        let reset_at = 1_700_000_000.0;
        let unknown_first = [account(50.0, None), account(50.0, Some(reset_at))];
        assert_eq!(standing(&model, &unknown_first).reset, Some(reset_at));

        let known_first = [account(50.0, Some(reset_at)), account(50.0, None)];
        assert_eq!(standing(&model, &known_first).reset, Some(reset_at));

        let later = 1_700_000_500.0;
        let earlier_wins = [account(50.0, Some(later)), account(50.0, Some(reset_at))];
        assert_eq!(standing(&model, &earlier_wins).reset, Some(reset_at));
    }
}
