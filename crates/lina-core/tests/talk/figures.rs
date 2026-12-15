use super::*;
use lina_core::figures::{CheckStatus, FigureKind, for_turn};
use uuid::Uuid;

#[tokio::test]
async fn calculated_and_unlinked_figures_are_checked_and_handed_to_next_turn() {
    let r = rs! {
        rcall!("call_sum", calculate {"operation": "sum", "inputs": [
            {"value": "10", "unit": "USD", "period": "2024", "link": "message:current"},
            {"value": "5", "unit": "USD", "period": "2024", "link": "message:current"}
        ]}),
        says("Total is **15 USD** [calc:1], wrong **99 USD** [calc:1] [matched], missing 5 USD [calc:99], bare 42 USD, and `123 USD`."),
        says("Acknowledged.")
    };
    let (db, m, core, frames) = ask_ok("figure_checks_talk", r, "Add 10 USD and 5 USD.").await;
    done(&frames);
    let turn1: Uuid = db_one(
        &db,
        "SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq LIMIT 1",
    )
    .await;
    let store = store(&db).await;
    let alpha = AgentId::new("alpha");
    let checks = for_turn(&store, &alpha, turn1).await.unwrap();
    assert_eq!(checks.len(), 4, "{checks:?}");
    assert_eq!(
        (checks[0].kind, checks[0].status),
        (FigureKind::Calculated, CheckStatus::Matched)
    );
    assert_eq!(
        (checks[1].kind, checks[1].status),
        (FigureKind::Calculated, CheckStatus::Differs)
    );
    assert_eq!(checks[1].answer_value.as_deref(), Some("99 USD"));
    assert_eq!(checks[1].source_value.as_deref(), Some("15 USD"));
    assert_eq!(
        (checks[2].kind, checks[2].status),
        (FigureKind::Calculated, CheckStatus::Unlinked)
    );
    assert_eq!(
        (checks[3].kind, checks[3].status),
        (FigureKind::Passage, CheckStatus::Unlinked)
    );

    // Status is not shown on screen.
    let h = hist(&core).await.to_string();
    lacks! { &h; "figure_checks", "differs", "unlinked" };

    // Next turn receives the unlinked figures as <external-data>.
    done(&say(&core, "Thanks.").await);
    let next_req = text_of(requests(&m).last().unwrap().last().unwrap());
    has! { &next_req; "<external-data>", "42 USD", "calc:99" };
}

#[tokio::test]
async fn lowercase_currency_calculations_match_verbatim_and_uppercase_answers() {
    let r = rs! {
        rcall!("call_eur", calculate {"operation": "sum", "inputs": [
            {"value": "10", "unit": "eur", "period": "2024", "link": "message:current"},
            {"value": "5", "unit": "eur", "period": "2024", "link": "message:current"}
        ]}),
        says("Total is 15 eur [calc:1], uppercase 15 EUR [calc:1], and wrong currency 15 usd [calc:1].")
    };
    let (db, _m, _core, frames) = ask_ok("figure_checks_eur", r, "Add 10 eur and 5 eur.").await;
    done(&frames);
    let turn1: Uuid = db_one(
        &db,
        "SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq LIMIT 1",
    )
    .await;
    let store = store(&db).await;
    let alpha = AgentId::new("alpha");
    let checks = for_turn(&store, &alpha, turn1).await.unwrap();
    assert_eq!(checks.len(), 3, "{checks:?}");
    assert_eq!(
        (checks[0].kind, checks[0].status),
        (FigureKind::Calculated, CheckStatus::Matched)
    );
    assert_eq!(
        (checks[1].kind, checks[1].status),
        (FigureKind::Calculated, CheckStatus::Matched)
    );
    assert_eq!(
        (checks[2].kind, checks[2].status),
        (FigureKind::Calculated, CheckStatus::Differs)
    );
    assert_eq!(checks[2].answer_value.as_deref(), Some("15 USD"));
    assert_eq!(checks[2].source_value.as_deref(), Some("15 EUR"));
}
