use super::Operation::*;
use super::*;

fn input(value: &str, unit: &str, period: &str) -> Input {
    Input {
        value: value.into(),
        unit: unit.into(),
        period: period.into(),
        link: "message:current".into(),
        sources: vec![],
    }
}

#[test]
fn korean_amounts_preserve_the_last_printed_place() {
    for (value, unit, number, base, step) in [
        (
            "1.20",
            "\u{c5b5}\u{c6d0}",
            "120000000",
            "\u{c6d0}",
            "1000000",
        ),
        (
            "1.2\u{c5b5}\u{c6d0}",
            "",
            "120000000",
            "\u{c6d0}",
            "10000000",
        ),
        (
            "2,500 \u{b9cc}",
            "\u{c6d0}",
            "25000000",
            "\u{c6d0}",
            "10000",
        ),
        (
            "3\u{c870} 2,000\u{c5b5}",
            "\u{c6d0}",
            "3200000000000",
            "\u{c6d0}",
            "100000000",
        ),
        (
            "1\u{c5b5} 3\u{cc9c}\u{b9cc}",
            "\u{c6d0}",
            "130000000",
            "\u{c6d0}",
            "10000000",
        ),
        ("1,234.50", "KRW", "1234.5", "\u{c6d0}", "0.01"),
        ("12.50%", "", "12.5", "%", "0.01"),
        ("-.5", "USD", "-0.5", "USD", "0.1"),
        ("-0.00", "ratio", "0", "ratio", "0.01"),
    ] {
        let parsed = parse_quantity(value, unit).unwrap();
        assert_eq!(
            (
                parsed.value.as_str(),
                parsed.unit.as_str(),
                parsed.step.as_str()
            ),
            (number, base, step)
        );
    }
    for (value, text) in [
        ("0", "0\u{c6d0}"),
        ("1000", "1,000\u{c6d0}"),
        ("10000", "1\u{b9cc}\u{c6d0}"),
        ("120000000", "1\u{c5b5} 2,000\u{b9cc}\u{c6d0}"),
        ("123456789", "1\u{c5b5} 2,345\u{b9cc} 6,789\u{c6d0}"),
        ("3200000000000", "3\u{c870} 2,000\u{c5b5}\u{c6d0}"),
        ("-1234.5", "-1,234.5\u{c6d0}"),
        ("100000000.25", "1\u{c5b5} 0.25\u{c6d0}"),
    ] {
        assert_eq!(format_quantity(value, "\u{c6d0}"), text);
        assert_eq!(parse_quantity(text, "").unwrap().value, value);
    }
    assert_eq!(format_quantity("12.5", "%"), "12.5%");
}

#[test]
fn rejects_invalid_and_ambiguous_amounts() {
    for (value, unit) in [
        ("", "\u{c6d0}"),
        ("1e5", ""),
        ("-", ""),
        (".", ""),
        ("1.2.3", ""),
        ("1,23", "\u{c6d0}"),
        ("1,234,", "\u{c6d0}"),
        ("1.2,3", ""),
        ("1 2", ""),
        ("1\u{c5b5}", "\u{c5b5}\u{c6d0}"),
        ("5\u{c5b5}", "%"),
        ("12%", "\u{c6d0}"),
        ("1\u{c5b5} 2\u{c5b5}", "\u{c6d0}"),
        ("1\u{c5b5} 12,345\u{b9cc}", "\u{c6d0}"),
        ("1.5\u{c5b5} 3\u{cc9c}\u{b9cc}", "\u{c6d0}"),
        ("1/3", ""),
        ("1.0000000000001", ""),
        (&"9".repeat(31), "\u{c6d0}"),
    ] {
        assert!(parse_quantity(value, unit).is_err(), "{value} {unit}");
    }
}

#[test]
fn the_same_fixed_inputs_produce_the_same_value_and_unit_on_every_run() {
    let won = |v| input(v, "\u{c6d0}", "unknown");
    let years = |a, b| vec![input(a, "\u{c6d0}", "2022"), input(b, "\u{c6d0}", "2024")];
    let year = |new| {
        vec![
            input("1", "\u{c6d0}", "2023"),
            input(new, "\u{c6d0}", "2024"),
        ]
    };
    for (op, inputs, value, unit) in [
        (Sum, vec![won("0.1"), won("0.2")], "0.3", "\u{c6d0}"),
        (
            Sum,
            vec![won("1.5\u{c5b5}"), won("2,500\u{b9cc}")],
            "175000000",
            "\u{c6d0}",
        ),
        (
            Sum,
            vec![won("9007199254740992"), won("1")],
            "9007199254740993",
            "\u{c6d0}",
        ),
        (Difference, vec![won("5"), won("7.5")], "-2.5", "\u{c6d0}"),
        (Ratio, vec![won("1"), won("512")], "0.00195313", "ratio"),
        (Ratio, vec![won("1"), won("-512")], "-0.00195313", "ratio"),
        (Share, vec![won("25"), won("200")], "12.5", "%"),
        (Margin, vec![won("-5"), won("50")], "-10", "%"),
        (GrowthRate, years("3", "2"), "-33.33333333", "%"),
        (Cagr, years("100", "121"), "10", "%"),
        (Cagr, years("100", "200"), "41.42135624", "%"),
        (Cagr, years("200", "100"), "-29.28932188", "%"),
        (Cagr, year("1.00000000005"), "0.00000001", "%"),
        (Cagr, year("0.99999999995"), "-0.00000001", "%"),
        (
            Cagr,
            vec![
                input("1", "\u{c6d0}", "2000"),
                input("2", "\u{c6d0}", "2100"),
            ],
            "0.69555501",
            "%",
        ),
        (
            Average,
            vec![won("1"), won("2"), won("4")],
            "2.33333333",
            "\u{c6d0}",
        ),
        (
            MovingAverage,
            vec![won("10"), won("20"), won("30")],
            "20",
            "\u{c6d0}",
        ),
        (
            DiscountedCashFlow,
            vec![input("10", "%", "annual"), won("110"), won("121")],
            "200",
            "\u{c6d0}",
        ),
        (
            DiscountedCashFlow,
            vec![input("3", "%", "annual"), won("100")],
            "97.08737864",
            "\u{c6d0}",
        ),
    ] {
        for _ in 0..2 {
            let (exact, base) = evaluate(op, &inputs).unwrap();
            assert_eq!(
                (exact.display_value(), base),
                (value.to_owned(), unit.to_owned()),
                "{op:?}"
            );
        }
    }
}

#[test]
fn invalid_operations_and_units_give_no_result() {
    let won = |v| input(v, "\u{c6d0}", "2024");
    for (op, inputs) in [
        (Sum, vec![]),
        (Sum, (0..65).map(|_| won("1")).collect()),
        (Difference, vec![won("1"), won("2"), won("3")]),
        (Ratio, vec![won("1"), won("0")]),
        (Share, vec![won("1"), won("-2")]),
        (GrowthRate, vec![won("0"), won("5")]),
        (Cagr, vec![won("1"), won("2")]),
        (Cagr, vec![input("1", "\u{c6d0}", "1923"), won("2")]),
        (MovingAverage, vec![won("1")]),
        (Average, vec![won("2"), input("1", "USD", "2024")]),
        (
            DiscountedCashFlow,
            vec![input("-100", "%", "annual"), won("1")],
        ),
        (DiscountedCashFlow, vec![won("2"), won("1")]),
    ] {
        assert!(evaluate(op, &inputs).is_err(), "{op:?}");
    }
    assert!(serde_json::from_str::<Operation>("\"multiply\"").is_err());
}

#[test]
fn the_half_step_applies_to_the_exact_result_before_display_rounding() {
    use Comparison::*;
    for (raw, unit, display, written, expected) in [
        ("1.25", "%", "1.25", "1.2%", Rounded),
        ("1.250000004", "%", "1.25", "1.2%", OutsideTolerance),
        ("-1.25", "%", "-1.25", "-1.2%", Rounded),
        ("-1.250000004", "%", "-1.25", "-1.2%", OutsideTolerance),
        ("0.000000005", "%", "0.00000001", "0.00000000%", Rounded),
        ("-0.000000005", "%", "-0.00000001", "0.00000000%", Rounded),
        (
            "0.000000005001",
            "%",
            "0.00000001",
            "0.00000000%",
            OutsideTolerance,
        ),
        (
            "-0.000000005001",
            "%",
            "-0.00000001",
            "0.00000000%",
            OutsideTolerance,
        ),
        (
            "0.000000000004",
            "%",
            "0",
            "0.000000000000%",
            OutsideTolerance,
        ),
        (
            "125000000",
            "\u{c6d0}",
            "125000000",
            "1.2\u{c5b5}\u{c6d0}",
            Rounded,
        ),
        (
            "125000000.000000004",
            "\u{c6d0}",
            "125000000",
            "1.2\u{c5b5}\u{c6d0}",
            OutsideTolerance,
        ),
        (
            "120000000",
            "\u{c6d0}",
            "120000000",
            "1.20\u{c5b5}\u{c6d0}",
            Matched,
        ),
        ("1", "\u{c6d0}", "1", "1%", DifferentUnit),
    ] {
        let (exact, base) =
            evaluate(Sum, &[input(raw, unit, "2024"), input("0", unit, "2024")]).unwrap();
        assert_eq!(exact.display_value(), display);
        assert_eq!(
            exact.compare_printed(&base, &parse_quantity(written, "").unwrap()),
            Some(expected),
            "{raw} vs {written}"
        );
    }
    for (new, written, expected) in [
        ("1.02515625", "1.2", Rounded),
        ("1.025156250001", "1.2", OutsideTolerance),
        ("0.97515625", "-1.2", Rounded),
        ("0.975156249999", "-1.2", OutsideTolerance),
    ] {
        let (exact, unit) = evaluate(
            Cagr,
            &[
                input("1", "\u{c6d0}", "2022"),
                input(new, "\u{c6d0}", "2024"),
            ],
        )
        .unwrap();
        assert_eq!(
            exact.compare_printed(&unit, &parse_quantity(written, "%").unwrap()),
            Some(expected)
        );
    }
}

#[test]
fn currency_codes_normalize_case_insensitively_across_evaluation_and_comparison() {
    use Comparison::*;
    let (exact_eur, eur_unit) = evaluate(
        Sum,
        &[input("10", "eur", "2024"), input("5", "eur", "2024")],
    )
    .unwrap();
    assert_eq!(eur_unit, "EUR");
    assert_eq!(
        exact_eur.compare_printed(&eur_unit, &parse_quantity("15 eur", "").unwrap()),
        Some(Matched)
    );
    assert_eq!(
        exact_eur.compare_printed(&eur_unit, &parse_quantity("15 EUR", "").unwrap()),
        Some(Matched)
    );
    assert_eq!(
        exact_eur.compare_printed(&eur_unit, &parse_quantity("15 usd", "").unwrap()),
        Some(DifferentUnit)
    );

    let (exact_jpy, jpy_unit) = evaluate(
        Sum,
        &[input("60", "jpy", "2024"), input("40", "jpy", "2024")],
    )
    .unwrap();
    assert_eq!(jpy_unit, "JPY");
    assert_eq!(
        exact_jpy.compare_printed(&jpy_unit, &parse_quantity("100 jpy", "").unwrap()),
        Some(Matched)
    );
    assert_eq!(
        exact_jpy.compare_printed(&jpy_unit, &parse_quantity("100 JPY", "").unwrap()),
        Some(Matched)
    );
}
