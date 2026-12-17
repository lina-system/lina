use super::Input;
use num_bigint::{BigInt, Sign};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

pub(super) const MAX_INPUTS: usize = 64;
const MAX_VALUE_BYTES: usize = 96;
const MAX_UNIT_BYTES: usize = 32;
const MAX_INTEGER_DIGITS: usize = 30;
const MAX_FRACTION_DIGITS: usize = 12;
const OUTPUT_SCALE: usize = 8;
const SCALES: [(&str, usize); 11] = [
    ("\u{c2ed}\u{b9cc}", 5),
    ("\u{bc31}\u{b9cc}", 6),
    ("\u{cc9c}\u{b9cc}", 7),
    ("\u{c2ed}\u{c5b5}", 9),
    ("\u{bc31}\u{c5b5}", 10),
    ("\u{cc9c}\u{c5b5}", 11),
    ("\u{cc9c}", 3),
    ("\u{b9cc}", 4),
    ("\u{c5b5}", 8),
    ("\u{c870}", 12),
    ("\u{acbd}", 16),
];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Sum,
    Difference,
    Ratio,
    Share,
    Margin,
    GrowthRate,
    Cagr,
    Average,
    MovingAverage,
    DiscountedCashFlow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quantity {
    pub value: String,
    pub unit: String,
    pub step: String,
}

struct Amount {
    scaled: BigInt,
    unit: String,
    step: BigInt,
}

fn power(places: usize) -> BigInt {
    BigInt::from(10).pow(places as u32)
}

fn decimal(value: &BigInt, places: usize) -> String {
    let sign = if value.sign() == Sign::Minus { "-" } else { "" };
    let digits = format!("{:0width$}", value.magnitude(), width = places + 1);
    let (integer, fraction) = digits.split_at(digits.len() - places);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("{sign}{integer}")
    } else {
        format!("{sign}{integer}.{fraction}")
    }
}

fn scale(text: &str) -> (usize, &str) {
    SCALES
        .iter()
        .find_map(|(word, exp)| {
            text.strip_prefix(word)
                .map(|rest| (*exp, rest.trim_start()))
        })
        .unwrap_or((0, text))
}

fn number(text: &str) -> Result<(BigInt, usize), &'static str> {
    const INVALID: &str = "Give a decimal number with at most 30 whole and 12 fractional digits.";
    let (integer, fraction) = text.split_once('.').unwrap_or((text, ""));
    if integer.contains(',') {
        let mut groups = integer.split(',');
        if !(1..=3).contains(&groups.next().unwrap().len()) || !groups.all(|g| g.len() == 3) {
            return Err(INVALID);
        }
    }
    let integer = integer.replace(',', "");
    if integer.len() > MAX_INTEGER_DIGITS
        || fraction.len() > MAX_FRACTION_DIGITS
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(INVALID);
    }
    let digits = format!("{integer}{fraction}")
        .parse()
        .map_err(|_| INVALID)?;
    Ok((digits, fraction.len()))
}

fn base_unit(text: &str) -> Result<String, &'static str> {
    if text.chars().count() > 16
        || !text
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '%' | '$' | '\u{20a9}'))
        || scale(text).0 != 0
    {
        return Err("Unrecognized unit.");
    }
    Ok(match text.to_lowercase().as_str() {
        "\u{c6d0}" | "krw" | "won" | "\u{20a9}" => "\u{c6d0}",
        "%" | "percent" | "pct" | "\u{d37c}\u{c13c}\u{d2b8}" => "%",
        "ratio" => "ratio",
        "$" | "usd" => "USD",
        "eur" => "EUR",
        "gbp" => "GBP",
        "jpy" => "JPY",
        "cny" => "CNY",
        "chf" => "CHF",
        "cad" => "CAD",
        "aud" => "AUD",
        "hkd" => "HKD",
        "sgd" => "SGD",
        _ => text,
    }
    .to_owned())
}

fn parse(value: &str, unit: &str) -> Result<Amount, &'static str> {
    if value.len() > MAX_VALUE_BYTES || unit.len() > MAX_UNIT_BYTES {
        return Err("Quantity text is too long.");
    }
    let value = value.trim();
    let mut rest = value.strip_prefix(['-', '+']).unwrap_or(value);
    let (unit_exp, unit) = scale(unit.trim());
    let mut total = BigInt::from(0);
    let mut previous = None;
    let (step, last_exp) = loop {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, ',' | '.')))
            .unwrap_or(rest.len());
        let (digits, places) = number(&rest[..end])?;
        let (mut exp, after) = scale(rest[end..].trim_start());
        if unit_exp > 0 {
            if exp > 0 || previous.is_some() {
                return Err("Use a scale only once.");
            }
            exp = unit_exp;
        }
        let step = power(MAX_FRACTION_DIGITS + exp - places);
        let part = digits * &step;
        if let Some(prev) = previous
            && (exp >= prev || part >= power(MAX_FRACTION_DIGITS + prev))
        {
            return Err("Use smaller groups after larger ones.");
        }
        total += part;
        rest = after;
        if !rest.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
            break (step, exp);
        }
        if exp == 0 || places != 0 {
            return Err("Invalid compound amount.");
        }
        previous = Some(exp);
    };
    let written = base_unit(rest)?;
    let unit = if unit.is_empty() {
        written.clone()
    } else {
        base_unit(unit)?
    };
    if !written.is_empty() && unit != written {
        return Err("Conflicting units.");
    }
    if unit == "%" && (previous.is_some() || last_exp > 0) {
        return Err("A percentage cannot carry a scale.");
    }
    Ok(Amount {
        scaled: if value.starts_with('-') {
            -total
        } else {
            total
        },
        unit,
        step,
    })
}

pub fn parse_quantity(value: &str, unit: &str) -> Result<Quantity, &'static str> {
    let amount = parse(value, unit)?;
    Ok(Quantity {
        value: decimal(&amount.scaled, MAX_FRACTION_DIGITS),
        unit: amount.unit,
        step: decimal(&amount.step, MAX_FRACTION_DIGITS),
    })
}

pub fn compare_quantities(source: &Quantity, printed: &Quantity) -> Option<Comparison> {
    let source_scaled = normalized(&source.value)?;
    let exact = Exact::Fraction(source_scaled, power(MAX_FRACTION_DIGITS));
    exact.compare_printed(&source.unit, printed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Matched,
    Rounded,
    DifferentUnit,
    OutsideTolerance,
}

#[derive(Debug)]
pub(super) enum Exact {
    Fraction(BigInt, BigInt),
    Growth {
        old: BigInt,
        new: BigInt,
        years: u32,
    },
}

impl Exact {
    pub(super) fn display_value(&self) -> String {
        match self {
            Self::Fraction(numerator, denominator) => rounded(numerator, denominator),
            Self::Growth { old, new, years } => rounded_growth(old, new, *years),
        }
    }

    fn compare_to(&self, point: &BigInt, scale: &BigInt) -> Ordering {
        match self {
            Self::Fraction(n, d) => {
                let order = (n * scale).cmp(&(point * d));
                if d.sign() == Sign::Minus {
                    order.reverse()
                } else {
                    order
                }
            }
            Self::Growth { old, new, years } => {
                let base = scale * 100u32;
                let factor = &base + point;
                if factor.sign() != Sign::Plus {
                    return Ordering::Greater;
                }
                (new * base.pow(*years)).cmp(&(old * factor.pow(*years)))
            }
        }
    }

    pub(super) fn compare_printed(&self, unit: &str, answer: &Quantity) -> Option<Comparison> {
        use Comparison::*;
        if unit != answer.unit && !(unit == "ratio" && answer.unit.is_empty()) {
            return Some(DifferentUnit);
        }
        let amount = normalized(&answer.value)?;
        let step = normalized(&answer.step)?;
        if step.sign() != Sign::Plus {
            return None;
        }
        let scale = power(MAX_FRACTION_DIGITS);
        let order = self.compare_to(&amount, &scale);
        if order == Ordering::Equal {
            return Some(Matched);
        }
        let edge = if order == Ordering::Greater {
            amount * 2 + step
        } else {
            amount * 2 - step
        };
        Some(if self.compare_to(&edge, &(scale * 2)) == order {
            OutsideTolerance
        } else {
            Rounded
        })
    }
}

fn normalized(text: &str) -> Option<BigInt> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if text.len() > MAX_VALUE_BYTES
        || fraction.len() > MAX_FRACTION_DIGITS
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let value: BigInt = format!("{whole}{fraction}").parse().ok()?;
    Some(value * power(MAX_FRACTION_DIGITS - fraction.len()))
}

fn rounded(numerator: &BigInt, denominator: &BigInt) -> String {
    let scaled = numerator * power(OUTPUT_SCALE);
    let mut result = &scaled / denominator;
    if (&scaled % denominator).magnitude() * 2u32 >= *denominator.magnitude() {
        result += if scaled.sign() == denominator.sign() {
            1
        } else {
            -1
        };
    }
    decimal(&result, OUTPUT_SCALE)
}

fn cagr(old: &BigInt, new: &BigInt, inputs: &[Input]) -> Result<Exact, &'static str> {
    let year = |input: &Input| {
        let year = input.period.trim();
        if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Give four-digit years.");
        }
        year.parse::<u32>().map_err(|_| "Give four-digit years.")
    };
    let years = year(&inputs[1])?
        .checked_sub(year(&inputs[0])?)
        .filter(|y| (1..=100).contains(y))
        .ok_or("Use a span of 1 to 100 years.")?;
    if old.sign() != Sign::Plus || new.sign() != Sign::Plus {
        return Err("CAGR needs positive values.");
    }
    Ok(Exact::Growth {
        old: old.clone(),
        new: new.clone(),
        years,
    })
}

fn rounded_growth(old: &BigInt, new: &BigInt, years: u32) -> String {
    let one = power(OUTPUT_SCALE + 2);
    let floor = (new * one.pow(years) / old).nth_root(years);
    let midpoint = (&floor * 2u32 + 1u32).pow(years) * old;
    let target = new * (&one * 2u32).pow(years);
    let lower_percent = floor - one;
    let rounded_percent = match target.cmp(&midpoint) {
        Ordering::Greater => lower_percent + 1,
        Ordering::Equal if lower_percent.sign() != Sign::Minus => lower_percent + 1,
        _ => lower_percent,
    };
    decimal(&rounded_percent, OUTPUT_SCALE)
}

pub(super) fn evaluate(
    operation: Operation,
    inputs: &[Input],
) -> Result<(Exact, String), &'static str> {
    use Exact::Fraction;
    use Operation::*;
    if !(2..=MAX_INPUTS).contains(&inputs.len()) {
        return Err("Give 2 to 64 inputs.");
    }
    let amounts = inputs
        .iter()
        .map(|i| parse(&i.value, &i.unit))
        .collect::<Result<Vec<_>, _>>()?;
    let unit = &amounts[1].unit;
    let offset = usize::from(matches!(operation, DiscountedCashFlow));
    if amounts[offset..].iter().any(|a| a.unit != *unit) {
        return Err("Input units do not match.");
    }
    let scale = power(MAX_FRACTION_DIGITS);
    let values = amounts.iter().map(|a| &a.scaled).collect::<Vec<_>>();
    let (value, unit) = match (operation, values.as_slice()) {
        (Sum, all) => (Fraction(all.iter().copied().sum(), scale), unit.as_str()),
        (Average | MovingAverage, all) => (
            Fraction(all.iter().copied().sum(), scale * all.len()),
            unit.as_str(),
        ),
        (Difference, &[a, b]) => (Fraction(a - b, scale), unit.as_str()),
        (Ratio, &[a, b]) if b.sign() != Sign::NoSign => (Fraction(a.clone(), b.clone()), "ratio"),
        (Share | Margin, &[a, b]) if b.sign() == Sign::Plus => (Fraction(a * 100, b.clone()), "%"),
        (GrowthRate, &[a, b]) if a.sign() == Sign::Plus => {
            (Fraction((b - a) * 100, a.clone()), "%")
        }
        (Cagr, &[a, b]) => (cagr(a, b, inputs)?, "%"),
        (DiscountedCashFlow, [rate, flows @ ..]) if amounts[0].unit == "%" => {
            let base = &scale * 100u32;
            let factor = &base + *rate;
            if factor.sign() != Sign::Plus {
                return Err("Discount rate must exceed -100%.");
            }
            let mut total = BigInt::from(0);
            let mut weight = BigInt::from(1);
            for flow in flows {
                weight *= &base;
                total = total * &factor + *flow * &weight;
            }
            (
                Fraction(total, scale * factor.pow(flows.len() as u32)),
                unit.as_str(),
            )
        }
        _ => return Err("Check the input count, rate unit, and denominator."),
    };
    Ok((value, unit.to_owned()))
}

pub fn format_quantity(value: &str, unit: &str) -> String {
    match unit {
        "" => return value.to_owned(),
        "%" => return format!("{value}%"),
        "\u{c6d0}" => (),
        _ => return format!("{value} {unit}"),
    }
    let unsigned = value.strip_prefix('-').unwrap_or(value);
    let (mut whole, fraction) = unsigned.split_at(unsigned.find('.').unwrap_or(unsigned.len()));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return format!("{value} \u{c6d0}");
    }
    let mut parts = Vec::new();
    for word in ["", "\u{b9cc}", "\u{c5b5}", "\u{c870}"] {
        let cut = if word == "\u{c870}" {
            0
        } else {
            whole.len().saturating_sub(4)
        };
        let digits = whole[cut..].trim_start_matches('0');
        let tail = if word.is_empty() { fraction } else { "" };
        if !digits.is_empty() || !tail.is_empty() {
            let mut text = if digits.is_empty() {
                "0".to_owned()
            } else {
                digits.to_owned()
            };
            for i in (1..text.len()).rev().skip(2).step_by(3) {
                text.insert(i, ',');
            }
            parts.push(format!("{text}{tail}{word}"));
        }
        whole = &whole[..cut];
    }
    if parts.is_empty() {
        return "0\u{c6d0}".to_owned();
    }
    parts.reverse();
    let sign = if value.starts_with('-') { "-" } else { "" };
    format!("{sign}{}\u{c6d0}", parts.join(" "))
}

#[cfg(test)]
mod tests;
