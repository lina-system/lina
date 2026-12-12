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
        ("1.20", "억원", "120000000", "원", "1000000"),
        ("1.2억원", "", "120000000", "원", "10000000"),
        ("2,500 만", "원", "25000000", "원", "10000"),
        ("3조 2,000억", "원", "3200000000000", "원", "100000000"),
        ("1억 3천만", "원", "130000000", "원", "10000000"),
        ("1,234.50", "KRW", "1234.5", "원", "0.01"),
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
        ("0", "0원"),
        ("1000", "1,000원"),
        ("10000", "1만원"),
        ("120000000", "1억 2,000만원"),
        ("123456789", "1억 2,345만 6,789원"),
        ("3200000000000", "3조 2,000억원"),
        ("-1234.5", "-1,234.5원"),
        ("100000000.25", "1억 0.25원"),
    ] {
        assert_eq!(format_quantity(value, "원"), text);
        assert_eq!(parse_quantity(text, "").unwrap().value, value);
    }
    assert_eq!(format_quantity("12.5", "%"), "12.5%");
}

#[test]
fn rejects_invalid_and_ambiguous_amounts() {
    for (value, unit) in [
        ("", "원"),
        ("1e5", ""),
        ("-", ""),
        (".", ""),
        ("1.2.3", ""),
        ("1,23", "원"),
        ("1,234,", "원"),
        ("1.2,3", ""),
        ("1 2", ""),
        ("1억", "억원"),
        ("5억", "%"),
        ("12%", "원"),
        ("1억 2억", "원"),
        ("1억 12,345만", "원"),
        ("1.5억 3천만", "원"),
        ("1/3", ""),
        ("1.0000000000001", ""),
        (&"9".repeat(31), "원"),
    ] {
        assert!(parse_quantity(value, unit).is_err(), "{value} {unit}");
    }
}

#[test]
fn the_same_fixed_inputs_produce_the_same_value_and_unit_on_every_run() {
    let won = |v| input(v, "원", "unknown");
    let years = |a, b| vec![input(a, "원", "2022"), input(b, "원", "2024")];
    let year = |new| vec![input("1", "원", "2023"), input(new, "원", "2024")];
    for (op, inputs, value, unit) in [
        (Sum, vec![won("0.1"), won("0.2")], "0.3", "원"),
        (Sum, vec![won("1.5억"), won("2,500만")], "175000000", "원"),
        (
            Sum,
            vec![won("9007199254740992"), won("1")],
            "9007199254740993",
            "원",
        ),
        (Difference, vec![won("5"), won("7.5")], "-2.5", "원"),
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
            vec![input("1", "원", "2000"), input("2", "원", "2100")],
            "0.69555501",
            "%",
        ),
        (
            Average,
            vec![won("1"), won("2"), won("4")],
            "2.33333333",
            "원",
        ),
        (
            MovingAverage,
            vec![won("10"), won("20"), won("30")],
            "20",
            "원",
        ),
        (
            DiscountedCashFlow,
            vec![input("10", "%", "annual"), won("110"), won("121")],
            "200",
            "원",
        ),
        (
            DiscountedCashFlow,
            vec![input("3", "%", "annual"), won("100")],
            "97.08737864",
            "원",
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
    let won = |v| input(v, "원", "2024");
    for (op, inputs) in [
        (Sum, vec![]),
        (Sum, (0..65).map(|_| won("1")).collect()),
        (Difference, vec![won("1"), won("2"), won("3")]),
        (Ratio, vec![won("1"), won("0")]),
        (Share, vec![won("1"), won("-2")]),
        (GrowthRate, vec![won("0"), won("5")]),
        (Cagr, vec![won("1"), won("2")]),
        (Cagr, vec![input("1", "원", "1923"), won("2")]),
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
        ("125000000", "원", "125000000", "1.2억원", Rounded),
        (
            "125000000.000000004",
            "원",
            "125000000",
            "1.2억원",
            OutsideTolerance,
        ),
        ("120000000", "원", "120000000", "1.20억원", Matched),
        ("1", "원", "1", "1%", DifferentUnit),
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
        let (exact, unit) =
            evaluate(Cagr, &[input("1", "원", "2022"), input(new, "원", "2024")]).unwrap();
        assert_eq!(
            exact.compare_printed(&unit, &parse_quantity(written, "%").unwrap()),
            Some(expected)
        );
    }
}
