use crate::calculate::{Call, format_quantity, record};
use crate::tools::{Ctx, Needs, Step, Tools, err, obj};
use serde_json::json;

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "calculate",
        "Calculate a figure for the answer. Use one unit across inputs (Korean scales can differ). Difference subtracts the second from the first. Ratio divides the first by the second. Share takes part then total, margin takes profit then revenue. Growth rate and cagr take old then new, with four-digit years for cagr. Moving average takes the whole window in order. Discounted cash flow takes the discount rate in % then annual payments from year one. Print the result with its [calc:id] link.",
        obj!({
            "operation": {"type": "string", "enum": ["sum", "difference", "ratio", "share", "margin", "growth_rate", "cagr", "average", "moving_average", "discounted_cash_flow"]},
            "inputs": {"type": "array", "minItems": 2, "maxItems": 64, "items": {
                "type": "object", "additionalProperties": false,
                "properties": {
                    "value": {"type": "string", "description": "Decimal number as text"},
                    "unit": {"type": "string", "description": "Use KRW, a Korean unit of won, USD, % or ratio"},
                    "period": {"type": "string", "description": "Period covered, or unknown"},
                    "link": {"type": "string", "description": "From this turn: message:current for the person's words, tool:<call_id>, span:<id> or calc:<id>"}
                },
                "required": ["value", "unit", "period", "link"]
            }}
        }, "operation", "inputs"),
        Step::Other,
        None,
        |_| String::new(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let call = serde_json::from_value::<Call>(args).map_err(|_| err("Give a named operation and linked inputs."))?;
            Ok(ctx.tx(async |tx| {
                let result = record(tx, ctx.turn, call).await?.map_err(err)?;
                Ok(json!({"value": result.value, "unit": result.unit, "link": result.link,
                    "display": format_quantity(&result.value, &result.unit)}))
            }).await)
        },
    );
}
