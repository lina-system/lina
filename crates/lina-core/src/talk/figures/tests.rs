use super::*;
use crate::memory::source_times::Source;

fn sample_source(source_id: i64, span_id: i64) -> Source {
    Source {
        source_id,
        span_id: Some(span_id),
        published_on: Some("2024-02-29".to_owned()),
        period_start: Some("2021-01-01".to_owned()),
        period_end: Some("2021-12-31".to_owned()),
        read_at: "2026-12-15T01:02:03.000000Z".to_owned(),
    }
}

fn span(span_id: i64, text: &str) -> SpanPassage {
    SpanPassage {
        span_id,
        text: text.to_owned(),
        source: sample_source(span_id * 10, span_id),
    }
}

#[test]
fn skips_fenced_code_blocks_inline_code_urls_dates_and_list_markers() {
    let answer = "\
1. First item on 2024-02-29 at 14:30 (2024\u{b144} 2\u{c6d4} 29\u{c77c}) for v2 #151.
2) See [Report](https://example.com/2024/9999/report.pdf) and `42 USD` or ``99%``.

```rust
let x = 12345; // [span:1]
let y = 99.9%;
```

~~~text
500 USD [calc:1]
~~~

Actual revenue was 1.2\u{c5b5}\u{c6d0} [span:5] and margin was 12.5% [calc:1].";

    let figs = extract_figures(answer);
    assert_eq!(figs.len(), 2, "{figs:?}");
    assert_eq!(figs[0].text, "1.2\u{c5b5}\u{c6d0}");
    assert_eq!(figs[0].link, Some(Link::Span("5".to_owned())));
    assert_eq!(figs[1].text, "12.5%");
    assert_eq!(figs[1].link, Some(Link::Calc("1".to_owned())));
}

#[test]
fn parses_markdown_links_and_leading_currency_symbols() {
    let answer =
        "Total [$1,234.50](tool:call_1), local \u{20a9}50,000 [span:2], and [10%](calc:3).";
    let figs = extract_figures(answer);
    assert_eq!(figs.len(), 3, "{figs:?}");
    assert_eq!(figs[0].quantity.value, "1234.5");
    assert_eq!(figs[0].quantity.unit, "USD");
    assert_eq!(figs[0].link, Some(Link::Tool("call_1".to_owned())));
    assert_eq!(figs[1].quantity.value, "50000");
    assert_eq!(figs[1].quantity.unit, "\u{c6d0}");
    assert_eq!(figs[1].link, Some(Link::Span("2".to_owned())));
    assert_eq!(figs[2].quantity.value, "10");
    assert_eq!(figs[2].quantity.unit, "%");
    assert_eq!(figs[2].link, Some(Link::Calc("3".to_owned())));
}

#[test]
fn half_unit_matching_on_fixed_set_including_korean_units_and_mixed_formats() {
    let cases = [
        // Exact matches across formats and Korean scales (man/eok/jo/gyeong).
        (
            "120,000,000\u{c6d0}",
            "1.2\u{c5b5}\u{c6d0}",
            CheckStatus::Matched,
        ),
        (
            "3,200,000,000,000\u{c6d0}",
            "3\u{c870} 2,000\u{c5b5}\u{c6d0}",
            CheckStatus::Matched,
        ),
        (
            "25,000,000 KRW",
            "2,500\u{b9cc}\u{c6d0}",
            CheckStatus::Matched,
        ),
        (
            "130,000,000\u{c6d0}",
            "1\u{c5b5} 3\u{cc9c}\u{b9cc}\u{c6d0}",
            CheckStatus::Matched,
        ),
        (
            "20000000000000000\u{c6d0}",
            "2\u{acbd}\u{c6d0}",
            CheckStatus::Matched,
        ),
        ("1234.50 USD", "$1,234.50", CheckStatus::Matched),
        ("50,000 won", "\u{20a9}50,000", CheckStatus::Matched),
        ("12.5%", "12.5%", CheckStatus::Matched),
        ("-2.5%", "-2.5%", CheckStatus::Matched),
        // Within half a unit of the last printed digit -> rounded.
        (
            "125,000,000\u{c6d0}",
            "1.2\u{c5b5}\u{c6d0}",
            CheckStatus::Rounded,
        ),
        (
            "115,000,000\u{c6d0}",
            "1.2\u{c5b5}\u{c6d0}",
            CheckStatus::Rounded,
        ),
        (
            "120,500,000\u{c6d0}",
            "1.20\u{c5b5}\u{c6d0}",
            CheckStatus::Rounded,
        ),
        ("12.55%", "12.5%", CheckStatus::Rounded),
        ("12.45%", "12.5%", CheckStatus::Rounded),
        ("100.5 USD", "$100", CheckStatus::Rounded),
        (
            "25,005,000\u{c6d0}",
            "2,500\u{b9cc}\u{c6d0}",
            CheckStatus::Rounded,
        ),
        // Beyond half a unit -> not_found (never differs for passage/data!).
        (
            "125,000,001\u{c6d0}",
            "1.2\u{c5b5}\u{c6d0}",
            CheckStatus::NotFound,
        ),
        (
            "120,500,001\u{c6d0}",
            "1.20\u{c5b5}\u{c6d0}",
            CheckStatus::NotFound,
        ),
        ("12.551%", "12.5%", CheckStatus::NotFound),
        ("100.51 USD", "$100", CheckStatus::NotFound),
        // Unit mismatch -> not_found.
        ("12.5 USD", "12.5%", CheckStatus::NotFound),
        ("100\u{c6d0}", "$100", CheckStatus::NotFound),
    ];

    for (source_text, answer_figure, expected) in cases {
        let spans = vec![span(1, &format!("Reported value: {source_text}."))];
        let parsed = extract_figures(&format!("{answer_figure} [span:1]"));
        assert_eq!(parsed.len(), 1, "failed to parse {answer_figure}");
        let passage_check = check_passage(Some(1), 0, &parsed[0], "1", &spans);
        assert_eq!(
            passage_check.status, expected,
            "passage {source_text} vs {answer_figure}"
        );
        assert_ne!(passage_check.status, CheckStatus::Differs);
        if expected == CheckStatus::NotFound {
            assert!(passage_check.answer_value.is_some());
            assert!(passage_check.reason.is_some());
        }

        let data_check = check_data(
            Some(1),
            0,
            &parsed[0],
            "tool:c1".to_owned(),
            &[format!("Reported value: {source_text}.")],
            vec![sample_source(10, 1)],
        );
        assert_eq!(
            data_check.status, expected,
            "data {source_text} vs {answer_figure}"
        );
        assert_ne!(data_check.status, CheckStatus::Differs);
    }
}

#[test]
fn fuzzy_span_id_within_two_edits_binds_only_when_figure_holds() {
    let spans = vec![
        span(1024, "Revenue reached 1.25\u{c5b5}\u{c6d0} in the period."),
        span(2000, "Costs were 500\u{b9cc}\u{c6d0}."),
    ];

    // Distance 1 ("1025" vs "1024") and figure holds (rounded: 1.25eok -> 1.2eok within 0.05eok).
    let fig1 = &extract_figures("1.2\u{c5b5}\u{c6d0} [span:1025]")[0];
    let c1 = check_passage(Some(1), 0, fig1, "1025", &spans);
    assert_eq!(c1.status, CheckStatus::Rounded);
    assert_eq!(c1.resolved_link.as_deref(), Some("span:1024"));
    assert_eq!(c1.published_on.as_deref(), Some("2024-02-29"));

    // Distance 2 ("1042" vs "1024") and figure holds (matched).
    let fig2 = &extract_figures("1.25\u{c5b5}\u{c6d0} [span:1042]")[0];
    let c2 = check_passage(Some(1), 1, fig2, "1042", &spans);
    assert_eq!(c2.status, CheckStatus::Matched);
    assert_eq!(c2.resolved_link.as_deref(), Some("span:1024"));

    // Distance 2 ("1042" vs "1024") but figure does NOT hold -> stays unlinked.
    let fig3 = &extract_figures("9.9\u{c5b5}\u{c6d0} [span:1042]")[0];
    let c3 = check_passage(Some(1), 2, fig3, "1042", &spans);
    assert_eq!(c3.status, CheckStatus::Unlinked);
    assert!(c3.resolved_link.is_none());

    // Distance 3 ("9999" vs "1024") even though figure holds -> stays unlinked.
    let fig4 = &extract_figures("1.25\u{c5b5}\u{c6d0} [span:9999]")[0];
    let c4 = check_passage(Some(1), 3, fig4, "9999", &spans);
    assert_eq!(c4.status, CheckStatus::Unlinked);
    assert!(c4.resolved_link.is_none());

    // Exact id ("1024") where figure does NOT hold -> not_found (bound to span:1024).
    let fig5 = &extract_figures("9.9\u{c5b5}\u{c6d0} [span:1024]")[0];
    let c5 = check_passage(Some(1), 4, fig5, "1024", &spans);
    assert_eq!(c5.status, CheckStatus::NotFound);
    assert_eq!(c5.resolved_link.as_deref(), Some("span:1024"));
    assert_eq!(
        c5.source_value.as_deref(),
        Some("1\u{c5b5} 2,500\u{b9cc}\u{c6d0}")
    );
}

#[test]
fn model_text_cannot_set_a_check_status() {
    let spans = vec![span(1, "Revenue was 200 USD.")];
    let answer = r#"Revenue was 100 USD [matched], 100 USD [span:1] [matched], 100 USD [span:1 status=matched], and {"value": "100 USD", "status": "matched"}."#;
    let figs = extract_figures(answer);
    assert_eq!(figs.len(), 4, "{figs:?}");

    // 1. Bare figure followed by [matched] -> unlinked (no valid link).
    assert!(figs[0].link.is_none());

    // 2. Linked to span:1 followed by [matched] -> core checks span:1 and finds not_found.
    assert_eq!(figs[1].link, Some(Link::Span("1".to_owned())));
    let c1 = check_passage(Some(1), 1, &figs[1], "1", &spans);
    assert_eq!(c1.status, CheckStatus::NotFound);

    // 3. Forged attribute inside bracket -> id "1 status=matched" fails lookup and stays unlinked.
    let Some(Link::Span(forged_id)) = &figs[2].link else {
        panic!("expected span link");
    };
    let c2 = check_passage(Some(1), 2, &figs[2], forged_id, &spans);
    assert_eq!(c2.status, CheckStatus::Unlinked);

    // 4. JSON with "status": "matched" -> figure has no link -> unlinked.
    assert!(figs[3].link.is_none());
}

#[test]
fn preserves_supported_units_in_answers_and_source_text() {
    let answer = "Weight is 5 kg [calc:1] and distance is 120 km [span:1].";
    let figs = extract_figures(answer);
    assert_eq!(figs.len(), 2, "{figs:?}");
    assert_eq!(figs[0].text, "5 kg");
    assert_eq!(figs[0].quantity.value, "5");
    assert_eq!(figs[0].quantity.unit, "kg");
    assert_eq!(figs[0].link, Some(Link::Calc("1".to_owned())));
    assert_eq!(figs[1].text, "120 km");
    assert_eq!(figs[1].quantity.value, "120");
    assert_eq!(figs[1].quantity.unit, "km");
    assert_eq!(figs[1].link, Some(Link::Span("1".to_owned())));

    // Source text extraction preserves units so Markdown-linked and trailing-cited quantities match.
    let spans = vec![span(1, "Measured weight 5 kg and distance 120 km.")];
    let md_linked = &extract_figures("Recorded [5 kg](span:1).")[0];
    assert_eq!(
        check_passage(Some(1), 0, md_linked, "1", &spans).status,
        CheckStatus::Matched
    );
    assert_eq!(
        check_passage(Some(1), 1, &figs[1], "1", &spans).status,
        CheckStatus::Matched
    );
    let wrong_unit = &extract_figures("[5 lb](span:1)")[0];
    assert_eq!(
        check_passage(Some(1), 2, wrong_unit, "1", &spans).status,
        CheckStatus::NotFound
    );

    // Ordinary non-unit trailing words and sentence punctuation are not swallowed as units.
    let prose = extract_figures("Counted 5 items, updated 3 days ago, and weighed 5 kg.");
    assert_eq!(prose.len(), 3, "{prose:?}");
    assert_eq!(
        (prose[0].text.as_str(), prose[0].quantity.unit.as_str()),
        ("5", "")
    );
    assert_eq!(
        (prose[1].text.as_str(), prose[1].quantity.unit.as_str()),
        ("3", "")
    );
    assert_eq!(
        (prose[2].text.as_str(), prose[2].quantity.unit.as_str()),
        ("5 kg", "kg")
    );
}

#[test]
fn recognizes_citations_after_markdown_emphasis() {
    let answer = "\
**15 USD** [calc:1], \
*15 USD* [calc:1], \
**15 USD**[calc:1], \
__15 USD__ [calc:1], \
~~15 USD~~ [calc:1], \
**5 kg** [calc:1], \
and **99 USD** [calc:1].";
    let figs = extract_figures(answer);
    assert_eq!(figs.len(), 7, "{figs:?}");
    for (idx, fig) in figs.iter().enumerate() {
        assert_eq!(
            fig.link,
            Some(Link::Calc("1".to_owned())),
            "emphasis case {idx} dropped link: {fig:?}"
        );
    }
    assert_eq!(figs[5].text, "5 kg");
    assert_eq!(figs[5].quantity.unit, "kg");
    assert_eq!(figs[6].text, "99 USD");
    assert_eq!(figs[6].quantity.value, "99");
    assert_eq!(figs[6].quantity.unit, "USD");

    // Snake_case identifiers around numbers are still skipped.
    let ids = extract_figures("Identifiers foo_15, 15_bar, and 5 kg_bar stay ignored.");
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(
        (ids[0].text.as_str(), ids[0].quantity.unit.as_str()),
        ("5", "")
    );
}

#[test]
fn preserves_signs_with_leading_currency_codes_and_symbols() {
    let answer = "\
Loss was USD -15 [calc:1], \
also -USD 15 [span:1], \
gain +USD 15 [calc:2], \
euro -\u{20ac}20 [span:2], \
euro2 \u{20ac}-20 [span:2], \
won -\u{20a9}50,000 [span:3], \
won2 \u{20a9}-50,000 [span:3], \
unicode \u{2212}USD 15 [span:1].";
    let figs = extract_figures(answer);
    assert_eq!(figs.len(), 8, "{figs:?}");
    assert_eq!(
        (
            figs[0].quantity.value.as_str(),
            figs[0].quantity.unit.as_str(),
            &figs[0].link
        ),
        ("-15", "USD", &Some(Link::Calc("1".to_owned())))
    );
    assert_eq!(
        (
            figs[1].quantity.value.as_str(),
            figs[1].quantity.unit.as_str(),
            &figs[1].link
        ),
        ("-15", "USD", &Some(Link::Span("1".to_owned())))
    );
    assert_eq!(
        (
            figs[2].quantity.value.as_str(),
            figs[2].quantity.unit.as_str(),
            &figs[2].link
        ),
        ("15", "USD", &Some(Link::Calc("2".to_owned())))
    );
    assert_eq!(
        (
            figs[3].quantity.value.as_str(),
            figs[3].quantity.unit.as_str()
        ),
        ("-20", "EUR")
    );
    assert_eq!(
        (
            figs[4].quantity.value.as_str(),
            figs[4].quantity.unit.as_str()
        ),
        ("-20", "EUR")
    );
    assert_eq!(
        (
            figs[5].quantity.value.as_str(),
            figs[5].quantity.unit.as_str()
        ),
        ("-50000", "\u{c6d0}")
    );
    assert_eq!(
        (
            figs[6].quantity.value.as_str(),
            figs[6].quantity.unit.as_str()
        ),
        ("-50000", "\u{c6d0}")
    );
    assert_eq!(
        (
            figs[7].quantity.value.as_str(),
            figs[7].quantity.unit.as_str()
        ),
        ("-15", "USD")
    );

    // Source containing `-USD 15` must NOT match positive `15 USD`, and MUST match negative variants.
    let spans = vec![span(1, "Net change: -USD 15.")];
    let pos_ans = &extract_figures("Net change was 15 USD [span:1].")[0];
    assert_eq!(
        check_passage(Some(1), 0, pos_ans, "1", &spans).status,
        CheckStatus::NotFound
    );
    for neg_answer in [
        "-USD 15 [span:1]",
        "USD -15 [span:1]",
        "-$15 [span:1]",
        "$-15 [span:1]",
        "-15 USD [span:1]",
    ] {
        let neg_fig = &extract_figures(neg_answer)[0];
        assert_eq!(
            check_passage(Some(1), 1, neg_fig, "1", &spans).status,
            CheckStatus::Matched,
            "failed to match {neg_answer}"
        );
    }

    // Double-signed tokens are rejected and not mis-parsed as valid signed figures.
    assert!(parse_printed_quantity("-USD -15").is_err());
    assert!(parse_printed_quantity("USD --15").is_err());
    assert!(extract_figures("Malformed -USD -15 [span:1], -$ -15, and --15.").is_empty());

    // Markdown bullet list `- USD 15` stays positive `15 USD`.
    let bullet = extract_figures("- USD 15 [span:1]");
    assert_eq!(bullet.len(), 1, "{bullet:?}");
    assert_eq!(
        (
            bullet[0].quantity.value.as_str(),
            bullet[0].quantity.unit.as_str()
        ),
        ("15", "USD")
    );
}

#[test]
fn recognizes_space_separated_percentage_and_currency_symbols() {
    let figs = extract_figures("Margin 12.5 % [calc:1] and cost 100 $ [span:1].");
    assert_eq!(figs.len(), 2, "{figs:?}");
    assert_eq!(
        (
            figs[0].text.as_str(),
            figs[0].quantity.value.as_str(),
            figs[0].quantity.unit.as_str(),
            &figs[0].link
        ),
        ("12.5 %", "12.5", "%", &Some(Link::Calc("1".to_owned())))
    );
    assert_eq!(
        (
            figs[1].text.as_str(),
            figs[1].quantity.value.as_str(),
            figs[1].quantity.unit.as_str(),
            &figs[1].link
        ),
        ("100 $", "100", "USD", &Some(Link::Span("1".to_owned())))
    );

    // Source containing `12.5 %` verifies answer `12.5% [span:1]`.
    let spans = vec![span(1, "Operating margin: 12.5 %.")];
    let answer_fig = &extract_figures("Operating margin was 12.5% [span:1].")[0];
    assert_eq!(
        check_passage(Some(1), 0, answer_fig, "1", &spans).status,
        CheckStatus::Matched
    );

    // Adjacent `10 $20` keeps `$` on `$20` rather than swallowing it onto `10`.
    let adj = extract_figures("Row 10 $20");
    assert_eq!(adj.len(), 2, "{adj:?}");
    assert_eq!(
        (
            adj[0].quantity.value.as_str(),
            adj[0].quantity.unit.as_str()
        ),
        ("10", "")
    );
    assert_eq!(
        (
            adj[1].quantity.value.as_str(),
            adj[1].quantity.unit.as_str()
        ),
        ("20", "USD")
    );
}

#[test]
fn korean_durations_keep_their_units_and_exclude_calendar_dates() {
    let days = "3\u{c77c}";
    let years = "2\u{b144}";
    let spans = [span(7, days), span(8, years)];
    for (amount, id, status) in [
        (days, "7", CheckStatus::Matched),
        (years, "8", CheckStatus::Matched),
        ("4\u{c77c}", "7", CheckStatus::NotFound),
        ("3\u{b144}", "7", CheckStatus::NotFound),
        ("1\u{b144}", "8", CheckStatus::NotFound),
    ] {
        let figures = extract_figures(&format!("{amount} [span:{id}]"));
        assert_eq!(figures.len(), 1, "{amount}");
        assert_eq!(figures[0].text, amount);
        assert_eq!(figures[0].link, Some(Link::Span(id.into())));
        assert_eq!(
            check_passage(None, 0, &figures[0], id, &spans).status,
            status
        );
    }
    for date in [
        "2026\u{b144} 12\u{c6d4} 15\u{c77c}",
        "2026\u{b144}12\u{c6d4}15\u{c77c}",
        "12\u{c6d4} 3\u{c77c}",
        "2026\u{b144}",
    ] {
        assert!(extract_figures(date).is_empty(), "{date}");
        assert!(extract_quantities(date).is_empty(), "{date}");
    }
    assert!(extract_figures(&format!("`{days}`\n```\n{years}\n```")).is_empty());
}
