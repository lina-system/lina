//! The usage view from magpie's usage summary: the period's totals and the same totals by model, provider, account
//! and caller key. A figure magpie does not give is null, never 0.

use serde_json::{Value, json};

use super::{digest, rows, text, unread};

/// Requests, tokens and cost of one row.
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
        let count = |field: &str| {
            let number = &row[field];
            number
                .as_i64()
                .or_else(|| number.as_f64().map(|n| n as i64))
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
        let count = |field: fn(&Self) -> Option<i64>| rows.iter().map(field).sum();
        Self {
            requests: count(|row| row.requests),
            total: count(|row| row.total),
            input: count(|row| row.input),
            output: count(|row| row.output),
            cache_read: count(|row| row.cache_read),
            cost: rows.iter().map(|row| row.cost).sum(),
        }
    }

    /// `head`, then the row's figures.
    fn row<const N: usize>(&self, head: [(&str, Value); N]) -> Value {
        let figures = [
            ("requests", json!(self.requests)),
            (
                "tokens",
                json!({
                    "total": self.total, "input": self.input, "output": self.output,
                    "cacheRead": self.cache_read,
                }),
            ),
            ("costUsd", json!(self.cost)),
        ];
        Value::Object(
            head.into_iter()
                .chain(figures)
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
        )
    }
}

pub(super) fn view(data: &Value, range: &str) -> Value {
    let models: Vec<(Option<&str>, Option<&str>, Totals)> = rows(data, "models")
        .map(|row| {
            (
                row["model"].as_str(),
                row["provider"].as_str(),
                Totals::of(row),
            )
        })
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
        .map(|(model, provider, totals)| {
            totals.row([("model", json!(model)), ("provider", json!(provider))])
        })
        .collect();
    let by_provider: Vec<Value> = providers
        .iter()
        .map(|(provider, group)| Totals::added(group).row([("provider", json!(provider))]))
        .collect();
    let by_account: Vec<Value> = rows(data, "accounts")
        .map(|row| Totals::of(row).row([("account", json!(account(row)))]))
        .collect();
    let mut machines: Vec<(&str, Totals)> = rows(data, "callerKeys")
        .filter_map(|row| Some((machine(row)?, Totals::of(row))))
        .collect();
    machines.sort_by_key(|(name, _)| *name);
    let by_machine: Vec<Value> = machines
        .iter()
        .map(|(name, totals)| totals.row([("machine", json!(name))]))
        .collect();
    Totals::of(data).row([
        ("range", json!(range)),
        ("generatedAt", Value::Null),
        ("byModel", json!(by_model)),
        ("byProvider", json!(by_provider)),
        ("byAccount", json!(by_account)),
        ("byMachine", json!(by_machine)),
        ("errors", json!([])),
    ])
}

/// The view of a magpie that could not be read: every figure and list unknown.
pub(super) fn unknown(range: &str, message: String) -> Value {
    Totals::default().row([
        ("range", json!(range)),
        ("generatedAt", Value::Null),
        ("byModel", Value::Null),
        ("byProvider", Value::Null),
        ("byAccount", Value::Null),
        ("byMachine", Value::Null),
        ("errors", unread(message)),
    ])
}

/// The account as magpie names it; a name that is an address is shown as a hash.
fn account(row: &Value) -> Option<String> {
    let name = text(row, "name").or_else(|| text(row, "account"))?;
    Some(if name.contains('@') {
        format!("#{}", digest(name))
    } else {
        name.to_owned()
    })
}

/// The caller key's name: the machine that calls magpie with it. A key with no name is no machine.
fn machine(row: &Value) -> Option<&str> {
    ["callerKeyName", "name"]
        .into_iter()
        .find_map(|field| text(row, field))
}
