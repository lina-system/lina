// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Typed results a handed step returns to the core, and the conditions a later step starts on.

use std::fmt;

const MAX_KEY_CHARS: usize = 40;
const MAX_TEXT_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Boolean,
    Integer,
    String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Boolean(bool),
    Integer(i64),
    String(String),
}

impl Value {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Boolean(_) => Kind::Boolean,
            Self::Integer(_) => Kind::Integer,
            Self::String(_) => Kind::String,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    /// The output equals the expected value of the same kind.
    Equals(Value),
    /// An integer output is at most this budget.
    AtMost(i64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputError {
    InvalidKey {
        key: String,
    },
    Duplicate {
        key: String,
    },
    TextTooLong {
        key: String,
    },
    Missing {
        key: String,
    },
    WrongType {
        key: String,
        expected: Kind,
        found: Kind,
    },
}

/// A validated output key, its typed value and the SHA-256 of the result it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedOutput {
    key: String,
    value: Value,
    source: [u8; 32],
}

impl TypedOutput {
    pub fn new(
        key: impl Into<String>,
        value: Value,
        source: [u8; 32],
    ) -> Result<Self, OutputError> {
        let key = key.into();
        if !valid_key(&key) {
            return Err(OutputError::InvalidKey { key });
        }
        if matches!(&value, Value::String(text) if text.chars().count() > MAX_TEXT_CHARS) {
            return Err(OutputError::TextTooLong { key });
        }
        Ok(Self { key, value, source })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn kind(&self) -> Kind {
        self.value.kind()
    }

    /// The SHA-256 of the result this output was read from.
    pub fn source(&self) -> [u8; 32] {
        self.source
    }

    /// Whether this output satisfies `condition`, or why it cannot be judged.
    pub fn satisfies(&self, condition: &Condition) -> Result<bool, OutputError> {
        let expected = match (condition, &self.value) {
            (Condition::Equals(value), actual) if value.kind() == actual.kind() => {
                return Ok(actual == value);
            }
            (Condition::AtMost(limit), Value::Integer(n)) => return Ok(n <= limit),
            (Condition::Equals(value), _) => value.kind(),
            (Condition::AtMost(_), _) => Kind::Integer,
        };
        Err(OutputError::WrongType {
            key: self.key.clone(),
            expected,
            found: self.kind(),
        })
    }
}

fn valid_key(key: &str) -> bool {
    key.len() <= MAX_KEY_CHARS
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Check a named field from one step. Ambiguous or missing values block the next step.
pub fn evaluate(
    outputs: &[TypedOutput],
    key: &str,
    condition: &Condition,
) -> Result<bool, OutputError> {
    let mut matching = outputs.iter().filter(|output| output.key == key);
    let output = matching.next().ok_or_else(|| OutputError::Missing {
        key: key.to_owned(),
    })?;
    if matching.next().is_some() {
        return Err(OutputError::Duplicate {
            key: key.to_owned(),
        });
    }
    output.satisfies(condition)
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Boolean => "a boolean",
            Self::Integer => "a whole number",
            Self::String => "text",
        })
    }
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey { key } => write!(f, "invalid output key {key:?}"),
            Self::Duplicate { key } => write!(f, "the output {key} occurs twice"),
            Self::TextTooLong { key } => {
                write!(f, "the output {key} exceeds {MAX_TEXT_CHARS} characters")
            }
            Self::Missing { key } => write!(f, "the output {key} is missing"),
            Self::WrongType {
                key,
                expected,
                found,
            } => write!(f, "expected {expected} for {key}, received {found}"),
        }
    }
}

impl std::error::Error for OutputError {}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: [u8; 32] = [7; 32];

    fn output(key: &str, value: Value) -> TypedOutput {
        TypedOutput::new(key, value, SOURCE).unwrap()
    }

    #[test]
    fn accepts_valid_keys() {
        let longest = format!("a{}", "b".repeat(MAX_KEY_CHARS - 1));
        for key in ["a", "price", "lowest_price_2", "z9", longest.as_str()] {
            assert_eq!(output(key, Value::Boolean(true)).key(), key);
        }
    }

    #[test]
    fn refuses_invalid_keys() {
        let too_long = format!("a{}", "b".repeat(MAX_KEY_CHARS));
        for key in [
            "",
            "Price",
            "1price",
            "_price",
            "price-1",
            "price 1",
            "가격",
            too_long.as_str(),
        ] {
            let refused = TypedOutput::new(key, Value::Boolean(true), SOURCE);
            assert_eq!(
                refused,
                Err(OutputError::InvalidKey {
                    key: key.to_owned()
                }),
                "key {key:?} must be refused"
            );
        }
    }

    #[test]
    fn derives_kind_from_value() {
        assert_eq!(output("flag", Value::Boolean(true)).kind(), Kind::Boolean);
        assert_eq!(output("count", Value::Integer(3)).kind(), Kind::Integer);
        assert_eq!(
            output("label", Value::String("cheap".into())).kind(),
            Kind::String
        );
        assert_eq!(Value::Boolean(false).kind(), Kind::Boolean);
        assert_eq!(Value::Integer(-1).kind(), Kind::Integer);
        assert_eq!(Value::String(String::new()).kind(), Kind::String);
    }

    #[test]
    fn keeps_value_and_source_sha256() {
        let source: [u8; 32] = std::array::from_fn(|i| i as u8);
        let typed = TypedOutput::new("cheapest", Value::Integer(950), source).unwrap();
        assert_eq!(typed.key(), "cheapest");
        assert_eq!(typed.value(), &Value::Integer(950));
        assert_eq!(typed.source(), source);

        let same_elsewhere = TypedOutput::new("cheapest", Value::Integer(950), [0; 32]).unwrap();
        assert_ne!(typed, same_elsewhere);
    }

    #[test]
    fn evaluates_equals_of_each_kind() {
        for (expected, other) in [
            (Value::Boolean(true), Value::Boolean(false)),
            (Value::Integer(3), Value::Integer(4)),
            (
                Value::String("ready".into()),
                Value::String("waiting".into()),
            ),
        ] {
            let condition = Condition::Equals(expected.clone());
            assert_eq!(output("field", expected).satisfies(&condition), Ok(true));
            assert_eq!(output("field", other).satisfies(&condition), Ok(false));
        }
    }

    #[test]
    fn refuses_equals_on_another_kind() {
        let refused = output("price", Value::Integer(90))
            .satisfies(&Condition::Equals(Value::String("90".into())));
        assert_eq!(
            refused,
            Err(OutputError::WrongType {
                key: "price".into(),
                expected: Kind::String,
                found: Kind::Integer,
            })
        );
    }

    #[test]
    fn evaluates_numeric_budget_at_most() {
        for (amount, limit, allowed) in [
            (90, 120, true),
            (120, 120, true),
            (121, 120, false),
            (-5, 0, true),
        ] {
            let price = output("cheapest", Value::Integer(amount));
            assert_eq!(price.satisfies(&Condition::AtMost(limit)), Ok(allowed));
        }
    }

    #[test]
    fn refuses_budget_on_another_kind() {
        for (value, found) in [
            (Value::String("90".into()), Kind::String),
            (Value::Boolean(true), Kind::Boolean),
        ] {
            let refused = output("cheapest", value).satisfies(&Condition::AtMost(120));
            assert_eq!(
                refused,
                Err(OutputError::WrongType {
                    key: "cheapest".into(),
                    expected: Kind::Integer,
                    found,
                })
            );
        }
    }

    #[test]
    fn evaluates_named_output_among_others() {
        let outputs = [
            output("cheapest", Value::Integer(950)),
            output("currency", Value::String("EUR".into())),
            output("within", Value::Boolean(true)),
        ];
        assert!(evaluate(&outputs, "cheapest", &Condition::AtMost(1000)).unwrap());
        assert!(!evaluate(&outputs, "cheapest", &Condition::AtMost(900)).unwrap());
        assert!(
            evaluate(
                &outputs,
                "currency",
                &Condition::Equals(Value::String("EUR".into()))
            )
            .unwrap()
        );
        assert!(evaluate(&outputs, "within", &Condition::Equals(Value::Boolean(true))).unwrap());
    }

    #[test]
    fn ambiguous_values_cannot_start_a_step() {
        let outputs = [
            output("price", Value::Integer(99)),
            output("price", Value::Integer(101)),
        ];
        assert!(evaluate(&outputs, "price", &Condition::AtMost(100)).is_err());
    }

    #[test]
    fn text_limit_counts_characters() {
        assert!(TypedOutput::new("name", Value::String("가".repeat(200)), SOURCE).is_ok());
        assert!(TypedOutput::new("name", Value::String("가".repeat(201)), SOURCE).is_err());
    }

    #[test]
    fn reports_missing_output() {
        let outputs = [output("cheapest", Value::Integer(950))];
        assert_eq!(
            evaluate(&outputs, "lowest", &Condition::AtMost(1000)),
            Err(OutputError::Missing {
                key: "lowest".into()
            })
        );
        assert_eq!(
            evaluate(&[], "any", &Condition::AtMost(1)),
            Err(OutputError::Missing { key: "any".into() })
        );
    }

    #[test]
    fn reports_wrong_type_with_reason() {
        let outputs = [output("cheapest", Value::String("cheap".into()))];
        let refused = evaluate(&outputs, "cheapest", &Condition::AtMost(1000)).unwrap_err();
        assert_eq!(
            refused,
            OutputError::WrongType {
                key: "cheapest".into(),
                expected: Kind::Integer,
                found: Kind::String,
            }
        );
        assert_eq!(
            refused.to_string(),
            "expected a whole number for cheapest, received text"
        );
        assert_eq!(
            OutputError::Missing {
                key: "lowest".into()
            }
            .to_string(),
            "the output lowest is missing"
        );
        assert!(
            OutputError::InvalidKey {
                key: "Price".into()
            }
            .to_string()
            .contains("Price")
        );
    }
}
