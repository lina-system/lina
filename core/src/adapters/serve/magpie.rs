//! Magpie reads (`/models/state`, `/quota`, `/usage`, `/settings/models`), agent token usage (`/usage/agents`) and the
//! prompt-cache breaks of a day (`/usage/cache-breaks`).
//! A magpie that cannot be read answers 200 with null values and `errors` naming it: unknown is never 0 or empty.

pub(super) mod cache_breaks;
pub(super) mod world_usage;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use axum::routing::get;
use chrono::DateTime;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::time::{Instant, MissedTickBehavior, interval_at};

use super::{App, AppState, Refusal, Res, query, tagged_stamped};
use crate::goals;
use crate::goals::drive::person_zone;
use crate::model::ModelError;
use crate::quota::{self, History, Pace, Reading};
use crate::settings;
use crate::store::{AgentId, StoreError, Transaction};

const SERVICES: [(&str, &[&str]); 6] = [
    ("OpenAI", &["openai", "codex", "chatgpt"]),
    ("Claude", &["claude", "anthropic"]),
    ("Grok", &["grok", "xai"]),
    ("Gemini", &["gemini"]),
    ("Antigravity", &["antigravity"]),
    ("Cursor", &["cursor"]),
];
/// Service total window when it has no weekly or monthly one (lina#662).
const MAIN_WINDOW: [(&str, &str); 2] = [
    ("Antigravity", "custom:Gemini · 7 days"),
    ("Cursor", "custom:Total"),
];
const FIVE_HOURS: &str = "5 hours";
/// What the gateway last read, however old: it asks no provider for this.
const QUOTAS: &str = "/magpie/quotas?kept=1";
/// Every account and key of the gateway and whether it is on, which no quota card says.
const ACCOUNTS: &str = "/magpie/accounts";
/// A removed coding tool that older settings may still name (lina#973).
const REMOVED_RUNNER: &str = "omo";

/// A call's tokens by purpose from `public.model_calls`, falling back to ended turns without call rows; and, per
/// window, the calls whose tokens may be missing: those that answered with no token count, and those that failed.
const AGENT_USAGE_SUMS: &str = "WITH edge AS (
        SELECT $1::timestamptz AS at,
            $2::timestamptz AS day,
            $3::timestamptz AS week,
            $4::timestamptz AS month
    ), spent AS (
        SELECT started_at AS happened, purpose, usage, failed FROM public.model_calls
        WHERE coalesce(selection, '') NOT LIKE 'world:%'
    ), counted AS (
        -- Measured only when the gateway gave a number of tokens: `{}` or a count of null is no measure.
        SELECT happened, purpose, failed, CASE WHEN jsonb_typeof(usage) = 'object' AND EXISTS (
                SELECT FROM unnest(ARRAY['total_tokens', 'prompt_tokens', 'input_tokens', 'completion_tokens',
                    'output_tokens']) AS field WHERE jsonb_typeof(usage -> field) = 'number')
            THEN greatest(0, CASE
            WHEN jsonb_typeof(usage -> 'total_tokens') = 'number'
                THEN (usage ->> 'total_tokens')::numeric::bigint
            ELSE coalesce((CASE
                    WHEN jsonb_typeof(usage -> 'prompt_tokens') = 'number' THEN usage ->> 'prompt_tokens'
                    WHEN jsonb_typeof(usage -> 'input_tokens') = 'number' THEN usage ->> 'input_tokens'
                END)::numeric::bigint, 0)
                + coalesce((CASE
                    WHEN jsonb_typeof(usage -> 'completion_tokens') = 'number' THEN usage ->> 'completion_tokens'
                    WHEN jsonb_typeof(usage -> 'output_tokens') = 'number' THEN usage ->> 'output_tokens'
                END)::numeric::bigint, 0)
            END) END AS tokens
        FROM spent
    )
    SELECT purpose,
        coalesce(sum(tokens) FILTER (WHERE happened >= day AND happened <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE happened >= week AND happened <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE happened >= month AND happened <= at), 0)::bigint,
        count(*) FILTER (WHERE tokens IS NULL AND NOT failed AND happened >= day AND happened <= at),
        count(*) FILTER (WHERE tokens IS NULL AND NOT failed AND happened >= week AND happened <= at),
        count(*) FILTER (WHERE tokens IS NULL AND NOT failed AND happened >= month AND happened <= at),
        count(*) FILTER (WHERE failed AND happened >= day AND happened <= at),
        count(*) FILTER (WHERE failed AND happened >= week AND happened <= at),
        count(*) FILTER (WHERE failed AND happened >= month AND happened <= at)
    FROM counted CROSS JOIN edge GROUP BY purpose";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/models/state", get(models_state))
        .route("/quota", get(quota))
        .route("/usage", get(usage))
        .route("/usage/agents", get(agent_usage))
        .route("/usage/cache-breaks", get(cache_breaks::cache_breaks))
        .route("/usage/world", get(world_usage::world_usage))
        .route("/settings/models", get(models))
}

async fn fetch(app: &App, route: &str) -> Result<Value, String> {
    let data = app
        .services
        .model
        .read(route)
        .await
        .map_err(ModelError::into_message)?;
    if data.is_object() {
        return Ok(data);
    }
    let path = route.split('?').next().unwrap_or(route);
    Err(format!("magpie GET {path}: answered no object"))
}

fn unread(message: String) -> Value {
    json!([{"source": "magpie", "message": message}])
}

fn rows<'a>(data: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    data[name]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row.is_object())
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

/// Hashes names that may be email addresses so addresses never leave the host.
fn digest(text: &str) -> String {
    let mut hash = base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()));
    hash.truncate(12);
    hash
}

fn listed(data: &Value) -> Vec<&str> {
    rows(data, "data")
        .filter_map(|model| nonempty(&model["id"]))
        .collect()
}

async fn models_state(State(app): AppState, headers: HeaderMap) -> Response {
    let fields = match fetch(&app, "/models").await {
        Ok(data) => {
            let models: Vec<Value> = listed(&data)
                .into_iter()
                .map(|id| {
                    let provider = id.split_once('/').map(|(p, _)| p).filter(|p| !p.is_empty());
                    json!({"provider": provider, "model": id})
                })
                .collect();
            json!({"enabled": models.len(), "disabled": 0, "enabledModels": models, "errors": []})
        }
        Err(message) => {
            json!({"enabled": null, "disabled": null, "enabledModels": null, "errors": unread(message)})
        }
    };
    tagged_stamped(&headers, fields)
}

async fn attach_sights(
    tx: &Transaction<'_>,
    now: f64,
    accounts: &mut [Account],
) -> Result<(), StoreError> {
    let mut indices = Vec::new();
    let mut pairs = Vec::new();
    for (idx, account) in accounts.iter().enumerate() {
        if let Some(read_at) = account.read_at {
            indices.push(idx);
            pairs.push((account.id.as_str(), read_at));
        }
    }
    let seen = quota::observe_readings(tx, now, &pairs).await?;
    for (idx, first_seen_at) in indices.into_iter().zip(seen) {
        accounts[idx].first_seen_at = first_seen_at;
    }
    Ok(())
}

async fn quota(State(app): AppState, headers: HeaderMap) -> Res {
    let (cards, accounts_data) = tokio::join!(fetch(&app, QUOTAS), fetch(&app, ACCOUNTS));
    let fields = match cards {
        Ok(data) => {
            let mut accounts = quota_accounts(&data, false);
            let now = app.now();
            let history = app
                .services
                .store
                .shared_quiet(async |tx| {
                    attach_sights(tx, now, &mut accounts).await?;
                    History::read(tx).await
                })
                .await
                .map_err(Refusal::store)?;
            // The quotas stand without the accounts: what only those would tell is then `unknown`.
            let accounts_data = accounts_data.unwrap_or_else(|message| {
                eprintln!("lina-core: no account states: {message}");
                Value::Null
            });
            quota_view(accounts, &switches(&accounts_data), &history, now)
        }
        Err(message) => json!({"quota": null, "missing": null, "errors": unread(message)}),
    };
    Ok(tagged_stamped(&headers, fields))
}

/// Reads what the gateway keeps each [`quota::EVERY`] and stores each new reading of every account window, the short ones
/// the view keeps apart too.
pub(super) async fn sampling_quota(app: Arc<App>) {
    let store = &app.services.store;
    let due = store
        .shared_quiet(async |tx| quota::next_due(tx, app.now()).await)
        .await
        .unwrap_or_else(|error| {
            crate::store::report(&error);
            Duration::ZERO
        });
    let mut every = interval_at(Instant::now() + due, quota::EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let mut accounts = match fetch(&app, QUOTAS).await {
            Ok(data) => quota_accounts(&data, false),
            Err(message) => {
                eprintln!("lina-core: no quota sample: {message}");
                Vec::new()
            }
        };
        let now = app.now();
        if let Err(error) = store
            .shared_quiet(async |tx| {
                attach_sights(tx, now, &mut accounts).await?;
                let twins: Vec<&str> = accounts
                    .iter()
                    .filter(|account| account.twin)
                    .map(|account| account.id.as_str())
                    .collect();
                let readings: Vec<Reading> = accounts
                    .iter()
                    .filter(|account| !account.twin)
                    .flat_map(|account| {
                        let at = sample_at(account.read_at, account.first_seen_at, now);
                        account
                            .windows
                            .iter()
                            // The store refuses a NUL, and with it every sample of the round.
                            .filter(|w| w.not_read_since.is_none() && !w.key.contains('\0'))
                            .map(move |w| Reading {
                                account: &account.id,
                                window: &w.key,
                                at,
                                percent: w.percent,
                                reset: w.reset,
                            })
                    })
                    .collect();
                quota::record(tx, now, &twins, &readings).await
            })
            .await
        {
            crate::store::report(&error);
        }
    }
}

/// When the samples of an account reading are stored. A gateway whose clock is ahead names a time still to come:
/// that reading is dated at the core's first sight of it, so it stays one sample even across restarts.
fn sample_at(read_at: Option<f64>, first_seen_at: Option<f64>, now: f64) -> f64 {
    match read_at {
        None => now,
        Some(read_at) => first_seen_at.map_or(read_at.min(now), |seen| read_at.min(seen)),
    }
}

async fn usage(State(app): AppState, uri: Uri, headers: HeaderMap) -> Res {
    let range = query(&uri, "range").unwrap_or_else(|| "today".to_owned());
    if !["today", "7d", "30d"].contains(&range.as_str()) {
        return Err(Refusal::bad_request(
            "invalid_range",
            "range must be today, 7d or 30d",
        ));
    }
    let fields = match fetch(&app, &format!("/magpie/usage?period={range}")).await {
        Ok(data) => usage_view(&data, &range),
        Err(message) => usage_unknown(&range, message),
    };
    Ok(tagged_stamped(&headers, fields))
}

struct Window {
    key: String,
    percent: f64,
    reset: Option<f64>,
    /// When the window started again, if the gateway has not read it since: its 0 percent is then no reading.
    not_read_since: Option<f64>,
    /// A five-hour window stops a model but is never shown (lina#654): the view serves it apart from the others.
    short: bool,
}

/// A window's pace over the last five hours and over the last seven days.
#[derive(Clone, Copy)]
struct Paces {
    five_hours: Option<Pace>,
    seven_days: Option<Pace>,
}

impl Paces {
    fn of(history: &History, account: &Account, window: &Window, now: f64) -> Self {
        let samples: &[quota::Sample] = if account.twin {
            &[]
        } else {
            history.of(&account.id, &window.key)
        };
        Self {
            five_hours: quota::pace(samples, now, quota::FIVE_HOURS),
            seven_days: quota::pace(samples, now, quota::SEVEN_DAYS),
        }
    }
}

impl Window {
    fn view(&self, paces: Paces, read_at: Option<f64>, now: f64) -> Value {
        let runs_out = |pace| quota::runs_out(self.percent, self.reset, read_at, now, pace);
        json!({
            "key": self.key, "percent": self.percent,
            "left": (100.0 - self.percent).clamp(0.0, 100.0),
            "readAt": read_at, "notReadSince": self.not_read_since, "resetAt": self.reset,
            "ratePerHour": null, "warn": false,
            "ratePerHour5h": paces.five_hours.map(|p| p.per_hour),
            "ratePerHour7d": paces.seven_days.map(|p| p.per_hour),
            "spanHours5h": paces.five_hours.map(|p| p.hours),
            "spanHours7d": paces.seven_days.map(|p| p.hours),
            "runsOut5h": runs_out(paces.five_hours), "runsOut7d": runs_out(paces.seven_days),
        })
    }
}

/// How many seconds the gateway's clock may be ahead of the core's for its last reading to count as fresh.
const CLOCKS_APART: f64 = 600.0;

struct Account {
    provider: String,
    id: String,
    /// Another card of the same answer has this id too, as two keys of one name on another gateway do. In one history each
    /// step from one to the other looks like use, so neither is stored, what was stored is removed, and neither has a rate.
    twin: bool,
    plan: String,
    /// When the gateway read the windows, if it says so.
    read_at: Option<f64>,
    /// When the core first saw `read_at`, if it was dated ahead of the core's clock.
    first_seen_at: Option<f64>,
    /// The name [`ACCOUNTS`] lists the account by.
    pin: Option<String>,
    /// When the sign-in ends. The gateway says it of a Claude account only, from a week before.
    sign_in_ends: Option<f64>,
    /// The last reading failed, or the gateway serves an older one in its place. After a restart the gateway may name no
    /// failure any more, and `asOf` alone shows it.
    failed: bool,
    windows: Vec<Window>,
}

impl Account {
    fn saw_far_ahead(&self) -> bool {
        self.read_at
            .zip(self.first_seen_at)
            .is_some_and(|(at, seen)| at - seen > CLOCKS_APART)
    }

    /// The first that holds. The gateway has no field for an account that is signed out: apart from `signInEnds` it is
    /// only words in `error`, whose meaning is never read. Such an account is `unknown` once a reading
    /// fails or is too old for a 5-hour rate: the gateway may keep an old reading and never try again.
    fn state(&self, on: Option<bool>, now: f64) -> &'static str {
        if self.sign_in_ends.is_some_and(|end| end <= now) {
            return "reauth";
        }
        // A reading dated further ahead when first seen could be of any age even after that date arrives.
        let fresh = |at: f64| {
            !self.saw_far_ahead()
                && (-CLOCKS_APART..=quota::FIVE_HOURS.as_secs_f64()).contains(&(now - at))
        };
        match on {
            Some(false) => "paused",
            Some(true) if !self.failed && self.read_at.is_some_and(fresh) => "ok",
            _ => "unknown",
        }
    }
}

/// By pin, whether each account or key that [`ACCOUNTS`] lists is on.
fn switches(accounts: &Value) -> HashMap<&str, bool> {
    rows(accounts, "data")
        .filter_map(|row| Some((nonempty(&row["pin"])?, row["on"].as_bool()?)))
        .collect()
}

fn quota_accounts(data: &Value, balances: bool) -> Vec<Account> {
    let mut accounts: Vec<Account> = rows(data, "data")
        .filter(|card| balances || card["kind"] != "balance")
        .map(account)
        .collect();
    let mut cards: HashMap<String, usize> = HashMap::new();
    for account in &accounts {
        *cards.entry(account.id.clone()).or_default() += 1;
    }
    for account in &mut accounts {
        account.twin = cards[&account.id] > 1;
    }
    accounts
}

/// What names the account of a card for as long as it is the same account. `name` is the product's, so accounts share it.
/// - A signed-in account goes by its login and the last part of the provider path. The gateway takes `codex` and
///   `office/codex` of one login for one account and serves the copy it read last. The `pin` of a login does not count: it
///   is missing while the gateway cannot use the sign-in, though the account is the same. Two accounts under one login
///   pass as one, since nothing in the answer tells them apart.
/// - A key goes by its `pin`, a fingerprint. Its `user` is a name the person can change or give to two keys, and it is
///   missing while the key is the provider's only one. The whole path stays: keys of one name are not one key.
fn identity(card: &Value) -> String {
    let provider = card["provider"].as_str().unwrap_or_default();
    // Written the one way the gateway compares it.
    let known = |field: &str| nonempty(&card[field]).map(|value| value.trim().to_lowercase());
    if let Some(login) = known("user").filter(|_| card["kind"] == "subscription") {
        let provider = provider.rsplit('/').next().unwrap_or_default();
        return format!("{provider}:login:{login}");
    }
    let own = known("pin")
        .filter(|_| card["kind"] == "plan")
        .map(|pin| format!("pin:{pin}"))
        .or_else(|| known("user").map(|user| format!("user:{user}")))
        .unwrap_or_else(|| card["name"].as_str().unwrap_or_default().to_owned());
    format!("{provider}:{own}")
}

fn account(card: &Value) -> Account {
    let provider = card["provider"].as_str().unwrap_or_default();
    let mut windows: Vec<Window> = Vec::new();
    for w in rows(card, "windows") {
        let Some(name) = nonempty(&w["name"]) else {
            continue;
        };
        if truthy(&w["text"]) || truthy(&w["unlimited"]) || !w["balance"].is_null() {
            continue;
        }
        let Some(percent) = w["used"]
            .as_f64()
            .or_else(|| w["remaining"].as_f64().map(|r| 100.0 - r))
        else {
            continue;
        };
        let not_read_since = unix_time(&w["notReadSince"]);
        // Its percent is no reading, and without a time nothing would say so.
        if not_read_since.is_none() && !w["notReadSince"].is_null() {
            continue;
        }
        let field = match name.trim().to_lowercase().as_str() {
            FIVE_HOURS => Some("fiveHour"),
            "7 days" => Some("weekly"),
            "30 days" | "month" => Some("monthly"),
            _ => None,
        };
        let key = match field {
            Some(f) if !windows.iter().any(|h| h.key == f) => f.to_owned(),
            _ => format!("custom:{name}"),
        };
        windows.push(Window {
            short: key == "fiveHour"
                || name
                    .split('·')
                    .any(|p| p.trim().to_lowercase() == FIVE_HOURS),
            key,
            percent,
            // The gateway may still work out a reset for such a window, from the seconds that were left at its last reading.
            reset: unix_time(&w["resetsAt"]).filter(|_| not_read_since.is_none()),
            not_read_since,
        });
    }
    windows.sort_by_key(|w| match w.key.as_str() {
        "weekly" => 0,
        "monthly" => 1,
        _ => 2,
    });
    Account {
        provider: provider.to_owned(),
        id: digest(&format!("magpie:{}", identity(card))),
        twin: false,
        plan: nonempty(&card["plan"]).unwrap_or_default().to_owned(),
        // An older reading served in place of a new one may be dated by `asOf` alone.
        read_at: unix_time(&card["readAt"]).or_else(|| unix_time(&card["asOf"])),
        first_seen_at: None,
        pin: nonempty(&card["pin"]).map(str::to_owned),
        sign_in_ends: unix_time(&card["signInEnds"]),
        failed: truthy(&card["error"]) || truthy(&card["readError"]) || !card["asOf"].is_null(),
        windows,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn unix_time(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => {
            let n = number.as_f64()?;
            let seconds = if n > 1e11 { n / 1000.0 } else { n };
            // The store refuses a time no calendar reaches, and with it every sample of the round.
            let real = n > 0.0 && DateTime::from_timestamp(seconds as i64, 0).is_some();
            real.then_some(seconds)
        }
        Value::String(time) => DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|t| t.timestamp() as f64),
        _ => None,
    }
}

fn service_of(provider: &str) -> String {
    let lower = provider.to_lowercase();
    // Exact check so `google-antigravity` stays Antigravity while `google` is Gemini.
    if lower == "google" {
        return "Gemini".to_owned();
    }
    SERVICES
        .iter()
        .find(|(_, names)| names.iter().any(|name| lower.contains(name)))
        .map_or_else(|| provider.to_owned(), |(service, _)| (*service).to_owned())
}

fn main_window<'a>(service: &str, windows: &'a [Window]) -> Option<&'a Window> {
    let find = |key: &str| windows.iter().find(|w| w.key == key && !w.short);
    match MAIN_WINDOW.iter().find(|(name, _)| *name == service) {
        Some((_, key)) => find(key),
        None => find("weekly").or_else(|| find("monthly")),
    }
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn quota_view(
    accounts: Vec<Account>,
    on: &HashMap<&str, bool>,
    history: &History,
    now: f64,
) -> Value {
    let mut groups: Vec<(String, Vec<Account>)> = Vec::new();
    for account in accounts {
        let service = service_of(&account.provider);
        match groups.iter_mut().find(|(name, _)| *name == service) {
            Some((_, group)) => group.push(account),
            None => groups.push((service, vec![account])),
        }
    }
    let pos = |name: &str| SERVICES.iter().position(|(s, _)| *s == name);
    let missing: Vec<&str> = SERVICES
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| !groups.iter().any(|(n, _)| n == s))
        .collect();
    groups.sort_by(|(a, _), (b, _)| {
        (pos(a).unwrap_or(SERVICES.len()), a).cmp(&(pos(b).unwrap_or(SERVICES.len()), b))
    });
    let quota: Vec<Value> = groups
        .iter()
        .map(|(service, accounts)| {
            let mains: Vec<(f64, Paces)> = accounts
                .iter()
                .filter_map(|a| {
                    let main = main_window(service, &a.windows)?;
                    Some((main.percent, Paces::of(history, a, main, now)))
                })
                .collect();
            let percents: Vec<f64> = mains.iter().map(|(percent, _)| *percent).collect();
            // An account whose pace is not known yet is left out of the average, not counted as zero. The average covers
            // no more hours than the least covered account in it.
            let average = |of: fn(&Paces) -> Option<Pace>| {
                let known: Vec<Pace> = mains.iter().filter_map(|(_, p)| of(p)).collect();
                let rates: Vec<f64> = known.iter().map(|p| p.per_hour).collect();
                let shortest = known.iter().map(|p| p.hours).min_by(f64::total_cmp);
                (mean(&rates), shortest)
            };
            let (rate_5h, span_5h) = average(|p| p.five_hours);
            let (rate_7d, span_7d) = average(|p| p.seven_days);
            let accounts: Vec<Value> = accounts
                .iter()
                .enumerate()
                .map(|(index, account)| {
                    // A time still to come, or dated far ahead when first seen, says nothing about the age.
                    let read_at = account
                        .read_at
                        .filter(|at| *at <= now && !account.saw_far_ahead());
                    let on = account.pin.as_deref().and_then(|pin| on.get(pin).copied());
                    let windows = |short: bool| -> Vec<Value> {
                        account
                            .windows
                            .iter()
                            .filter(|w| w.short == short)
                            .map(|w| w.view(Paces::of(history, account, w, now), read_at, now))
                            .collect()
                    };
                    json!({
                        "id": account.id, "number": index + 1, "plan": account.plan,
                        "paused": on == Some(false), "active": false, "state": account.state(on, now),
                        "unavailable": account.windows.is_empty(),
                        "windows": windows(false), "shortWindows": windows(true),
                        "mainWindow": main_window(service, &account.windows).map(|m| &m.key),
                        "warn": false,
                    })
                })
                .collect();
            json!({
                "service": service, "percent": mean(&percents), "ratePerHour": null,
                "ratePerHour5h": rate_5h, "ratePerHour7d": rate_7d,
                "spanHours5h": span_5h, "spanHours7d": span_7d, "accounts": accounts,
            })
        })
        .collect();
    json!({"quota": quota, "missing": missing, "errors": []})
}

#[derive(Clone, Copy, Default)]
struct Totals {
    requests: Option<i64>,
    total: Option<i64>,
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cost: Option<f64>,
}

impl Totals {
    fn of(row: &Value) -> Self {
        let count = |f: &str| {
            row[f]
                .as_i64()
                .or_else(|| row[f].as_f64().map(|n| n as i64))
        };
        let (requests, unpriced) = (count("calls"), count("unpriced"));
        let (input, output, cache_read) = (count("input"), count("output"), count("cache_read"));
        // magpie prices no call of a row it counts all unpriced: its cost is unknown, not 0.
        let unpriced_all = requests.is_some_and(|calls| calls > 0) && unpriced == requests;
        Self {
            requests,
            total: [input, output, cache_read, count("cache_write")]
                .into_iter()
                .sum(),
            input,
            output,
            cache_read,
            cost: row["cost"].as_f64().filter(|_| !unpriced_all),
        }
    }

    fn added(rows: &[Self]) -> Self {
        let count = |f: fn(&Self) -> Option<i64>| rows.iter().map(f).sum();
        Self {
            requests: count(|r| r.requests),
            total: count(|r| r.total),
            input: count(|r| r.input),
            output: count(|r| r.output),
            cache_read: count(|r| r.cache_read),
            cost: rows.iter().map(|r| r.cost).sum(),
        }
    }

    fn row<const N: usize>(&self, head: [(&str, Value); N]) -> Value {
        let figures = [
            ("requests", json!(self.requests)),
            (
                "tokens",
                json!({"total": self.total, "input": self.input, "output": self.output, "cacheRead": self.cache_read}),
            ),
            ("costUsd", json!(self.cost)),
        ];
        Value::Object(
            head.into_iter()
                .chain(figures)
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }
}

fn usage_view(data: &Value, range: &str) -> Value {
    let models: Vec<(Option<&str>, Option<&str>, Totals)> = rows(data, "models")
        .map(|r| (r["model"].as_str(), r["provider"].as_str(), Totals::of(r)))
        .collect();
    let mut providers: Vec<(Option<&str>, Vec<Totals>)> = Vec::new();
    for (_, provider, totals) in &models {
        match providers.iter_mut().find(|(name, _)| name == provider) {
            Some((_, group)) => group.push(*totals),
            None => providers.push((*provider, vec![*totals])),
        }
    }
    let by_model: Vec<Value> = models
        .iter()
        .map(|(m, p, t)| t.row([("model", json!(m)), ("provider", json!(p))]))
        .collect();
    let by_provider: Vec<Value> = providers
        .iter()
        .map(|(p, g)| Totals::added(g).row([("provider", json!(p))]))
        .collect();
    let by_account: Vec<Value> = rows(data, "accounts")
        .map(|row| {
            let account = nonempty(&row["name"])
                .or_else(|| nonempty(&row["account"]))
                .map(|n| {
                    if n.contains('@') {
                        format!("#{}", digest(n))
                    } else {
                        n.to_owned()
                    }
                });
            Totals::of(row).row([("account", json!(account))])
        })
        .collect();
    let mut machines: Vec<(&str, Totals)> = rows(data, "callerKeys")
        .filter_map(|r| {
            Some((
                ["callerKeyName", "name"]
                    .into_iter()
                    .find_map(|f| nonempty(&r[f]))?,
                Totals::of(r),
            ))
        })
        .collect();
    machines.sort_by_key(|(name, _)| *name);
    let by_machine: Vec<Value> = machines
        .iter()
        .map(|(n, t)| t.row([("node", json!(n))]))
        .collect();
    Totals::of(data).row([
        ("range", json!(range)),
        ("generatedAt", Value::Null),
        ("byModel", json!(by_model)),
        ("byProvider", json!(by_provider)),
        ("byAccount", json!(by_account)),
        ("byNode", json!(by_machine)),
        ("errors", json!([])),
    ])
}

fn usage_unknown(range: &str, message: String) -> Value {
    Totals::default().row([
        ("range", json!(range)),
        ("generatedAt", Value::Null),
        ("byModel", Value::Null),
        ("byProvider", Value::Null),
        ("byAccount", Value::Null),
        ("byNode", Value::Null),
        ("errors", unread(message)),
    ])
}

struct ListedModel {
    provider: String,
    id: String,
}

struct MagpieState {
    models: Vec<ListedModel>,
    accounts: Vec<Account>,
    read: bool,
}

struct Standing {
    state: &'static str,
    left: Option<f64>,
    reset: Option<f64>,
    accounts: usize,
}

async fn models(State(app): AppState, headers: HeaderMap) -> Res {
    let settings = app
        .shared(async |tx| settings::settings_revision(tx, None).await)
        .await?
        .map(|r| r.settings)
        .unwrap_or_default();
    let read = async { Ok((fetch(&app, "/models").await?, fetch(&app, QUOTAS).await?)) };
    let (magpie, errors) = match read.await {
        Ok((listing, cards)) => (
            MagpieState {
                models: listed(&listing)
                    .into_iter()
                    .filter_map(|n| n.split_once('/').filter(|(p, _)| !p.is_empty()))
                    .map(|(p, id)| ListedModel {
                        provider: p.to_owned(),
                        id: id.to_owned(),
                    })
                    .collect(),
                accounts: quota_accounts(&cards, true),
                read: true,
            },
            json!([]),
        ),
        Err(message) => (
            MagpieState {
                models: Vec::new(),
                accounts: Vec::new(),
                read: false,
            },
            unread(message),
        ),
    };
    let worker = &settings["worker"];
    let fallback = nonempty(&worker["models"]["fallback"]);
    let runners: Vec<Value> = worker["runners"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(n, s)| s.is_object() && *n != REMOVED_RUNNER && s["type"] != REMOVED_RUNNER)
        .map(|(name, spec)| {
            let fb = nonempty(&spec["fallback_model"]).or(fallback);
            check_model(
                name,
                nonempty(&spec["model"]),
                fb,
                worker,
                &magpie,
                Some(("name", name)),
            )
        })
        .collect();
    let modes: Vec<Value> = worker["models"]["defaults"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(mode, v)| {
            check_model(
                &format!("{mode} 기본"),
                nonempty(v),
                fallback,
                worker,
                &magpie,
                Some(("mode", mode)),
            )
        })
        .collect();
    let last = check_model("대체", fallback, None, worker, &magpie, None);
    let warnings: Vec<&Value> = runners
        .iter()
        .chain(&modes)
        .chain([&last])
        .map(|r| &r["warning"])
        .filter(|w| !w.is_null())
        .collect();
    let models: Vec<Value> = magpie
        .models
        .iter()
        .map(|model| {
            let s = standing(model, &magpie.accounts);
            json!({"provider": model.provider, "id": model.id, "state": s.state, "left": s.left, "resetAt": s.reset, "accounts": s.accounts})
        })
        .collect();
    Ok(tagged_stamped(
        &headers,
        json!({"models": models, "runners": runners, "modes": modes, "fallback": last, "warnings": warnings, "errors": errors}),
    ))
}

fn headroom(account: &Account) -> Option<(f64, Option<f64>)> {
    let top = account.windows.iter().map(|w| w.percent).reduce(f64::max)?;
    let reset = account
        .windows
        .iter()
        .filter(|w| w.percent == top)
        .filter_map(|w| w.reset)
        .reduce(f64::min);
    Some((100.0 - top, reset))
}

fn standing(model: &ListedModel, accounts: &[Account]) -> Standing {
    let usable: Vec<&Account> = accounts
        .iter()
        .filter(|a| a.provider == model.provider)
        .collect();
    let heads: Vec<(f64, Option<f64>)> = usable.iter().filter_map(|a| headroom(a)).collect();
    // Most left wins; on a tie, the earliest reset wins.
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

fn resolve_model(value: &str, worker: &Value) -> Option<(String, String)> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return None;
    }
    if let Some((_, spec)) = worker["models"]["aliases"]
        .as_object()
        .into_iter()
        .flatten()
        .find(|(name, _)| name.to_lowercase() == trimmed.to_lowercase())
    {
        return Some((
            nonempty(&spec["provider"])?.to_owned(),
            nonempty(&spec["id"])?.to_owned(),
        ));
    }
    let named = match trimmed.rsplit_once(':') {
        Some((named, level)) if level == "off" || crate::wire::frame::EFFORTS.contains(&level) => {
            named
        }
        _ => trimmed,
    };
    let (provider, id) = named.split_once('/')?;
    Some((provider.to_owned(), id.to_owned()))
}

fn check_model(
    who: &str,
    value: Option<&str>,
    fallback: Option<&str>,
    worker: &Value,
    magpie: &MagpieState,
    extra: Option<(&str, &str)>,
) -> Value {
    let identity = value.and_then(|v| resolve_model(v, worker));
    let state = value.map(|_| match &identity {
        Some((provider, id)) if magpie.read => magpie
            .models
            .iter()
            .find(|m| m.provider == *provider && m.id == *id)
            .map_or("off", |m| standing(m, &magpie.accounts).state),
        _ => "unknown",
    });
    let usable = state.is_none_or(|s| matches!(s, "ok" | "unknown"));
    let warning = state.filter(|_| !usable).map(|state| {
        let said = match state {
            "off" => format!("{who} 모델이 꺼져 있습니다"),
            "out_of_quota" => format!("{who} 모델의 쿼터가 다 찼습니다"),
            _ => format!("{who} 모델을 쓸 계정이 없습니다"),
        };
        match (who, fallback) {
            ("대체", _) => format!("{said} · 다음 실행은 원래 모델로 갑니다"),
            (_, Some(fb)) => format!("{said} · 다음 실행은 {fb}로 갑니다"),
            (_, None) => format!("{said} · 대체 모델이 없습니다"),
        }
    });
    let mut row = json!({
        "model": value, "identity": identity.map(|(p, id)| format!("{p}/{id}")),
        "state": state, "usable": usable, "fallback": fallback, "warning": warning,
    });
    if let Some((field, name)) = extra {
        row[field] = json!(name);
    }
    row
}

#[derive(Clone, Copy, Default)]
struct Windows {
    today: i64,
    week: i64,
    month: i64,
}

impl Windows {
    fn add(&mut self, other: Windows) {
        self.today += other.today;
        self.week += other.week;
        self.month += other.month;
    }

    fn any(self) -> bool {
        self.today > 0 || self.week > 0 || self.month > 0
    }

    fn view(self) -> Value {
        json!({"today": self.today, "week": self.week, "month": self.month})
    }

    fn read(row: &tokio_postgres::Row, from: usize) -> Self {
        Self {
            today: row.get(from),
            week: row.get(from + 1),
            month: row.get(from + 2),
        }
    }
}

/// Tokens counted from the usage the gateway sent, and the calls whose tokens may be missing: `unmeasured` answered with no
/// token count, `failed` did not answer in full. A sum is whole only when both are zero.
#[derive(Clone, Copy, Default)]
struct Sums {
    tokens: Windows,
    unmeasured: Windows,
    failed: Windows,
}

impl Sums {
    fn add(&mut self, other: Sums) {
        self.tokens.add(other.tokens);
        self.unmeasured.add(other.unmeasured);
        self.failed.add(other.failed);
    }

    fn any(self) -> bool {
        self.tokens.any() || self.unmeasured.any() || self.failed.any()
    }

    fn view(self, extra: Option<(&str, &str)>) -> Value {
        let mut row = self.tokens.view();
        row["unmeasured"] = self.unmeasured.view();
        row["failed"] = self.failed.view();
        if let (Some((k, v)), Some(map)) = (extra, row.as_object_mut()) {
            map.insert(k.to_owned(), json!(v));
        }
        row
    }
}

async fn by_purpose(
    tx: &Transaction<'_>,
    now: std::time::SystemTime,
    day: std::time::SystemTime,
    week: std::time::SystemTime,
    month: std::time::SystemTime,
) -> Result<BTreeMap<String, Sums>, StoreError> {
    let mut sums: BTreeMap<String, Sums> = tx
        .query(AGENT_USAGE_SUMS, &[&now, &day, &week, &month])
        .await?
        .iter()
        .map(|r| {
            (
                r.get(0),
                Sums {
                    tokens: Windows::read(r, 1),
                    unmeasured: Windows::read(r, 4),
                    failed: Windows::read(r, 7),
                },
            )
        })
        .collect();
    for (purpose, tokens, unmeasured) in
        crate::talk::queries::completed_turn_usage(tx, now, day, week, month).await?
    {
        let entry = sums.entry(purpose).or_default();
        entry.tokens.today += tokens[0];
        entry.tokens.week += tokens[1];
        entry.tokens.month += tokens[2];
        entry.unmeasured.today += unmeasured[0];
        entry.unmeasured.week += unmeasured[1];
        entry.unmeasured.month += unmeasured[2];
    }
    Ok(sums)
}

async fn agent_usage(State(app): AppState, headers: HeaderMap) -> Res {
    let zone = person_zone(&app.services.store)
        .await
        .map_err(Refusal::store)?;
    let start_hour = app
        .shared(async |tx| settings::day_start_hour(tx).await)
        .await?;
    let now = crate::outgoing::now_utc();
    let tz = crate::day::parse_zone(&zone);
    let (day, week, month) = crate::day::period_starts(now, tz, start_hour);
    let (at_sys, day_sys, week_sys, month_sys) = (
        crate::day::to_sys(now),
        crate::day::to_sys(day),
        crate::day::to_sys(week),
        crate::day::to_sys(month),
    );
    let ids = app.shared(async |tx| goals::agents(tx).await).await?;
    let (mut rows, mut total, mut purposes) = (
        Vec::with_capacity(ids.len()),
        Sums::default(),
        BTreeMap::<String, Sums>::new(),
    );
    let mut merge = |spent: BTreeMap<String, Sums>| {
        let mut sums = Sums::default();
        for (purpose, each) in spent {
            sums.add(each);
            purposes.entry(purpose).or_default().add(each);
        }
        total.add(sums);
        sums
    };
    for agent in &ids {
        let spent = app
            .scoped(&AgentId::new(agent.id.clone()), async |tx| {
                by_purpose(tx, at_sys, day_sys, week_sys, month_sys).await
            })
            .await?;
        rows.push(merge(spent).view(Some(("agent", &agent.id))));
    }
    let no_agent = merge(
        app.shared(async |tx| by_purpose(tx, at_sys, day_sys, week_sys, month_sys).await)
            .await?,
    );
    let purposes: Vec<_> = purposes
        .into_iter()
        .filter(|(_, s)| s.any())
        .map(|(purpose, s)| s.view(Some(("purpose", &purpose))))
        .collect();
    Ok(tagged_stamped(
        &headers,
        json!({"zone": zone, "refinersIncluded": true, "agents": rows, "purposes": purposes, "noAgent": no_agent.view(None), "total": total.view(None)}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_suffix_keeps_the_listed_model_usable() {
        let magpie = MagpieState {
            models: vec![ListedModel {
                provider: "example".into(),
                id: "model:version".into(),
            }],
            accounts: vec![account(&json!({"provider": "example"}))],
            read: true,
        };
        for level in crate::world::agent::EFFORTS.iter().chain(["off"].iter()) {
            let saved = format!("example/model:version:{level}");
            let row = check_model("runner", Some(&saved), None, &Value::Null, &magpie, None);
            assert_eq!(row["identity"], "example/model:version", "{saved}");
            assert_eq!(row["usable"], true);
            assert_eq!(row["warning"], Value::Null);
        }
    }

    #[test]
    fn a_reading_from_a_clock_ahead_keeps_the_date_it_was_first_stored_at() {
        let (hour, start) = (3600.0, 1_800_000_000.0);
        let ahead = start + hour;
        // Served unchanged until the core's clock has passed the time it names.
        let kept =
            [0.0, 0.5, 1.5].map(|hours| sample_at(Some(ahead), Some(start), start + hours * hour));
        assert_eq!(kept, [start; 3]);
        let next = start + 2.0 * hour;
        assert_eq!(
            sample_at(Some(next), None, next + 60.0),
            next,
            "a new reading"
        );
    }

    #[test]
    fn an_account_seen_far_ahead_stays_unknown_when_that_date_arrives() {
        let start = 1_800_000_000.0;
        let far = start + 3.0 * 24.0 * 3600.0;
        let mut acct = account(&json!({"provider": "claude", "name": "main", "readAt": far}));
        acct.first_seen_at = Some(start);
        assert_eq!(acct.state(Some(true), start), "unknown");
        assert_eq!(acct.state(Some(true), far + 3600.0), "unknown");
        acct.first_seen_at = Some(far - 300.0);
        assert_eq!(acct.state(Some(true), far + 3600.0), "ok");
    }

    #[test]
    fn only_a_login_is_one_account_through_two_gateways() {
        let id = |kind: &str, provider: &str| {
            account(&json!({"kind": kind, "provider": provider, "user": "a"})).id
        };
        assert_eq!(id("subscription", "zai"), id("subscription", "office/zai"));
        assert_ne!(id("plan", "zai"), id("plan", "office/zai"), "two keys");
        assert_ne!(
            id("plan", "zai"),
            id("subscription", "zai"),
            "a key and a login"
        );
    }

    #[test]
    fn standing_orders_unknown_reset_behind_known_reset_on_tie() {
        let model = ListedModel {
            provider: "openai".to_owned(),
            id: "gpt-5".to_owned(),
        };
        let account = |reset| Account {
            provider: "openai".to_owned(),
            id: "acct".to_owned(),
            twin: false,
            plan: "pro".to_owned(),
            read_at: None,
            first_seen_at: None,
            pin: None,
            sign_in_ends: None,
            failed: false,
            windows: vec![Window {
                key: "weekly".to_owned(),
                percent: 50.0,
                reset,
                not_read_since: None,
                short: false,
            }],
        };
        let (early, late) = (1_700_000_000.0, 1_700_000_500.0);
        for pair in [
            [None, Some(early)],
            [Some(early), None],
            [Some(late), Some(early)],
        ] {
            assert_eq!(standing(&model, &pair.map(account)).reset, Some(early));
        }
    }
}
