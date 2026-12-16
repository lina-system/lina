use super::{Ctx, Needs, Step, Tools, err, parse_args, store_err};
use crate::host;
use crate::permissions::mcp_oauth::registration::Registration;
use serde::Deserialize;
use serde_json::{Value, json};

const NAME: &str = "mcp_connection";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: Action,
    url: String,
    route: String,
    account: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Connect,
    Remove,
}

pub(super) fn register(tools: &mut Tools, needs: &Needs<'_>) {
    let Some(runtime) = needs.services.mcp_oauth.clone() else {
        return;
    };
    tools.add(NAME,
        "Connect an OAuth MCP server from the owner's URL or remove a named connection on request. Use default for an unnamed account.",
        obj!({
            "action": {"enum":["connect","remove"], "type":"string"},
            "url": {"type":"string"},
            "route": {"type":"string"},
            "account": {"type":"string"}
        }, "action", "url", "route", "account"),
        Step::Other,
        None,
        |_| "MCP".to_owned(),
        (Ctx::new(needs), needs.turn.message.clone(), runtime),
        run,
    );
}

async fn run(
    (ctx, message, runtime): (
        Ctx,
        String,
        std::sync::Arc<crate::permissions::mcp_oauth::McpOAuthRuntime>,
    ),
    args: Value,
    call: String,
) -> Result<Value, Value> {
    let req: Request = parse_args(NAME, args)?;
    if matches!(req.action, Action::Remove) {
        let key = crate::permissions::mcp_oauth::GrantKey::new(
            ctx.agent.as_str(),
            req.route,
            req.account,
        );
        runtime
            .remove_connection(key, ctx.turn, &message, &req.url)
            .await
            .map_err(err)?;
        return Ok(json!({"removed":true}));
    }
    let parts: Value = ctx
        .store
        .scoped(&ctx.agent, async |tx| {
            let row = tx
                .query_opt(
                    "SELECT native->'input'->'parts' FROM talk.messages
                    WHERE uid=$1 AND turn_id=$2 AND conversation_id=$3 AND speaker='owner'
                    AND native->'owner_device'='true'::jsonb",
                    &[&message, &ctx.turn, &ctx.conv.to_string()],
                )
                .await?;
            Ok(row.map_or(Value::Null, |r| r.get(0)))
        })
        .await
        .map_err(store_err)?;
    let named = |target: &str| {
        parts.as_array().is_some_and(|parts| {
            parts.iter().any(|p| {
                p["text"]
                    .as_str()
                    .is_some_and(|s| s.split_whitespace().any(|word| word == target))
            })
        })
    };
    if !named(&req.url) {
        return Err(err(
            "Give the exact server URL directly on an owner device.",
        ));
    }

    let proposal = Registration::discover(&req.url, &req.route, &req.account)
        .await
        .map_err(err)?;
    let question = proposal.question(ctx.agent.as_str());
    ctx.store
        .scoped(&ctx.agent, async |tx| {
            host::record_card(
                tx,
                (&ctx.agent, ctx.conv, ctx.turn),
                &call,
                NAME,
                &json!(proposal),
                &question,
                None,
            )
            .await
        })
        .await
        .map_err(store_err)?;
    Err(err(host::CARD))
}
