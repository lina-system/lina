mod math;

pub use crate::memory::source_times::Source;
use crate::memory::source_times::{self, Origin};
use crate::permissions::redact;
use crate::store::{AgentId, Store, StoreError, Transaction};
pub use math::{
    Comparison, Operation, Quantity, compare_quantities, format_quantity, parse_quantity,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub value: String,
    pub unit: String,
    pub period: String,
    pub link: String,
    #[serde(default)]
    pub sources: Vec<Source>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Call {
    operation: Operation,
    inputs: Vec<Input>,
}

#[derive(Debug)]
pub struct Calculation {
    pub link: String,
    pub operation: Operation,
    pub inputs: Vec<Input>,
    pub value: String,
    pub unit: String,
    exact: math::Exact,
}

impl Calculation {
    pub fn compare_printed(&self, printed: &Quantity) -> Option<Comparison> {
        self.exact.compare_printed(&self.unit, printed)
    }
}

const LOAD: &str = "SELECT jsonb_build_object('operation', operation, 'inputs', inputs), value, unit
    FROM talk.calculations WHERE turn_id = $1 AND row_id = $2 AND agent_id = public.lina_current_agent()";
const SAVE: &str = "INSERT INTO talk.calculations (agent_id, turn_id, operation, inputs, value, unit)
    VALUES (public.lina_current_agent(), $1, $2::jsonb->>'operation', $2::jsonb->'inputs', $3, $4) RETURNING row_id";
const MESSAGE: &str = "SELECT message_id FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner' AND forgotten_at IS NULL
      AND agent_id = public.lina_current_agent() AND ($2::bigint IS NULL OR message_id = $2)
      AND (native -> 'input' IS NULL OR jsonb_path_exists(native, '$.input.parts[*] ? (@.type != \"forwarded\")'))
    ORDER BY message_id DESC LIMIT 1";
const TOOL: &str = "SELECT message_id,
        ARRAY(SELECT jsonb_array_elements_text(native -> 'repeated_sources')::bigint)
    FROM talk.messages
    WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 AND forgotten_at IS NULL
      AND agent_id = public.lina_current_agent() LIMIT 2";

fn positive(id: &str) -> Option<i64> {
    id.parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == id)
}

pub(crate) async fn record(
    tx: &Transaction<'_>,
    turn: Uuid,
    mut call: Call,
) -> Result<Result<Calculation, &'static str>, StoreError> {
    let (exact, unit) = match math::evaluate(call.operation, &call.inputs) {
        Ok(result) => result,
        Err(reason) => return Ok(Err(reason)),
    };
    for input in &call.inputs {
        if !input.sources.is_empty()
            || [&input.period, &input.unit, &input.link, &input.value]
                .iter()
                .any(|s| {
                    s.trim().is_empty()
                        || s.len() > 256
                        || s.chars().any(char::is_control)
                        || redact::would_mask(s)
                })
        {
            return Ok(Err(
                "Give each input a number, a unit, a period and a link only.",
            ));
        }
    }
    let mut run = Run {
        tx,
        turn,
        remaining: math::MAX_INPUTS,
    };
    if !run.resolve(&mut call.inputs, false).await? {
        return Ok(Err(
            "Use a link from this turn for each input and the exact result for a previous calculation.",
        ));
    }
    let value = exact.display_value();
    let id: i64 = tx
        .query_one(SAVE, &[&turn, &json!(&call), &value, &unit])
        .await?
        .get(0);
    Ok(Ok(Calculation {
        link: format!("calc:{id}"),
        operation: call.operation,
        inputs: call.inputs,
        value,
        unit,
        exact,
    }))
}

pub(crate) async fn rerun_tx(
    tx: &Transaction<'_>,
    turn: Uuid,
    link: &str,
) -> Result<Option<Calculation>, StoreError> {
    Run {
        tx,
        turn,
        remaining: math::MAX_INPUTS,
    }
    .load(link, None)
    .await
}

pub async fn rerun(
    store: &Store,
    agent: &AgentId,
    turn: Uuid,
    link: &str,
) -> Result<Option<Calculation>, StoreError> {
    store
        .scoped(agent, async |tx| rerun_tx(tx, turn, link).await)
        .await
}

struct Run<'a, 'b> {
    tx: &'a Transaction<'b>,
    turn: Uuid,
    remaining: usize,
}

impl Run<'_, '_> {
    async fn load(
        &mut self,
        link: &str,
        operand: Option<&Input>,
    ) -> Result<Option<Calculation>, StoreError> {
        let Some(id) = link.strip_prefix("calc:").and_then(positive) else {
            return Ok(None);
        };
        let Some(row) = self.tx.query_opt(LOAD, &[&self.turn, &id]).await? else {
            return Ok(None);
        };
        let Ok(mut call) = serde_json::from_value::<Call>(row.get::<_, Value>(0)) else {
            return Ok(None);
        };
        if !self.resolve(&mut call.inputs, true).await? {
            return Ok(None);
        }
        let Ok((exact, unit)) = math::evaluate(call.operation, &call.inputs) else {
            return Ok(None);
        };
        let value = exact.display_value();
        if let Some(input) = operand {
            let Ok(q) = parse_quantity(&input.value, &input.unit) else {
                return Ok(None);
            };
            if row.get::<_, &str>(1) != value
                || row.get::<_, &str>(2) != unit
                || q.value != value
                || q.unit != unit
            {
                return Ok(None);
            }
        }
        Ok(Some(Calculation {
            link: link.to_owned(),
            operation: call.operation,
            inputs: call.inputs,
            value,
            unit,
            exact,
        }))
    }

    async fn resolve(&mut self, inputs: &mut [Input], replay: bool) -> Result<bool, StoreError> {
        let Some(left) = self.remaining.checked_sub(inputs.len()) else {
            return Ok(false);
        };
        self.remaining = left;
        let mut count = 0;
        for input in inputs {
            let Some((kind, id)) = input.link.split_once(':') else {
                return Ok(false);
            };
            let sources = match kind {
                "message" => {
                    let message = match id {
                        "current" if !replay => None,
                        _ => match positive(id) {
                            Some(n) => Some(n),
                            None => return Ok(false),
                        },
                    };
                    let Some(row) = self.tx.query_opt(MESSAGE, &[&self.turn, &message]).await?
                    else {
                        return Ok(false);
                    };
                    input.link = format!("message:{}", row.get::<_, i64>(0));
                    Vec::new()
                }
                "tool" if !id.is_empty() => {
                    let rows = self.tx.query(TOOL, &[&self.turn, &id]).await?;
                    let [row] = rows.as_slice() else {
                        return Ok(false);
                    };
                    let origin = Origin::Message {
                        id: row.get(0),
                        repeated: row.get(1),
                    };
                    source_times::for_input(self.tx, self.turn, origin).await?
                }
                "span" => {
                    let Some(span) = positive(id) else {
                        return Ok(false);
                    };
                    let sources =
                        source_times::for_input(self.tx, self.turn, Origin::Span(span)).await?;
                    if sources.is_empty() {
                        return Ok(false);
                    }
                    sources
                }
                "calc" => {
                    let Some(previous) = Box::pin(self.load(&input.link, Some(input))).await?
                    else {
                        return Ok(false);
                    };
                    previous
                        .inputs
                        .into_iter()
                        .flat_map(|i| i.sources)
                        .collect()
                }
                _ => return Ok(false),
            };
            count += sources.len();
            if count > math::MAX_INPUTS || replay && sources != input.sources {
                return Ok(false);
            }
            input.sources = sources;
        }
        Ok(true)
    }
}
