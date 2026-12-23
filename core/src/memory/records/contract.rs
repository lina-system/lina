//! What a record type declares, and the values an entry of it takes.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::permissions::redact;

const MAX_FIELDS: usize = 40;
const MAX_TITLE: usize = 80;
const MAX_UNIT: usize = 20;
const MAX_TEXT: usize = 500;
/// Digits enough for any measurement or amount, and few enough that a sum stays exact and short.
const MAX_NUMBER: usize = 30;
const LARGEST: f64 = 1e15;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refused(String);

/// A lower-case name of a type or a field: `body_weight`.
fn named(name: &str) -> bool {
    name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn line(text: &str, most: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= most && !text.contains(char::is_control)
}

/// The name of a record type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordType(String);

impl RecordType {
    pub fn parse(name: &str) -> Result<Self, Refused> {
        if named(name) {
            Ok(Self(name.to_owned()))
        } else {
            Err(Refused(format!(
                "{} is no record type name: use lower-case letters, digits and _, starting with a letter",
                quoted(name)
            )))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Text,
    Number,
    Boolean,
    /// A calendar date, `YYYY-MM-DD`.
    Date,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type")]
    pub of: FieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub unit: Option<String>,
    /// Whether the entries of a day add up to a day total: true of energy eaten, false of body weight.
    #[serde(default)]
    pub total: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    title: String,
    fields: Vec<Field>,
}

/// The field contract of one version of a type. It exists only once checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Declared")]
pub struct Contract {
    title: String,
    fields: Vec<Field>,
}

impl TryFrom<Declared> for Contract {
    type Error = Refused;

    fn try_from(Declared { title, fields }: Declared) -> Result<Self, Refused> {
        let refuse = |why: String| Err(Refused(why));
        if !line(&title, MAX_TITLE) {
            return refuse(format!(
                "title must be one line of 1 to {MAX_TITLE} characters"
            ));
        }
        if fields.is_empty() || fields.len() > MAX_FIELDS {
            return refuse(format!("a type declares 1 to {MAX_FIELDS} fields"));
        }
        for (at, field) in fields.iter().enumerate() {
            let name = quoted(&field.name);
            if !named(&field.name) {
                return refuse(format!(
                    "{name} is no field name: use lower-case letters, digits and _, starting with a letter"
                ));
            }
            if fields[..at]
                .iter()
                .any(|earlier| earlier.name == field.name)
            {
                return refuse(format!("field {name} is declared twice"));
            }
            if field.of != FieldType::Number && (field.unit.is_some() || field.total) {
                return refuse(format!(
                    "field {name}: only a number has a unit or a day total"
                ));
            }
            if field
                .unit
                .as_deref()
                .is_some_and(|unit| !line(unit, MAX_UNIT))
            {
                return refuse(format!(
                    "field {name}: unit must be one line of 1 to {MAX_UNIT} characters"
                ));
            }
        }
        Ok(Self { title, fields })
    }
}

impl Contract {
    pub fn parse(contract: Value) -> Result<Self, String> {
        serde_json::from_value(contract).map_err(|error| error.to_string())
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The values an entry keeps, in the order declared. A null, and a required field left out, is kept as null: the
    /// value is unknown. The first value outside the contract refuses them all, in one line that names its field.
    pub fn accept(&self, given: &Map<String, Value>) -> Result<Map<String, Value>, Refused> {
        if let Some(name) = given
            .keys()
            .find(|name| self.fields.iter().all(|field| field.name != **name))
        {
            let known: Vec<&str> = self.fields.iter().map(|f| f.name.as_str()).collect();
            return Err(Refused(format!(
                "{} is not a field of this type, which takes {}; a total is computed from the entries and never given",
                quoted(name),
                known.join(", ")
            )));
        }
        let mut kept = Map::new();
        for field in &self.fields {
            let value = match given.get(&field.name) {
                None if !field.required => continue,
                None | Some(Value::Null) => Value::Null,
                Some(value) => field.accept(value)?,
            };
            kept.insert(field.name.clone(), value);
        }
        Ok(kept)
    }
}

impl Field {
    fn accept(&self, value: &Value) -> Result<Value, Refused> {
        let wants = |what: String| {
            Refused(format!(
                "{} must be {what}, or null when unknown",
                self.name
            ))
        };
        match self.of {
            FieldType::Text => {
                let text = value.as_str().map(str::trim).filter(|text| {
                    !text.is_empty()
                        && text.chars().count() <= MAX_TEXT
                        && !text.contains(|c: char| c.is_control() && c != '\n')
                });
                let text =
                    text.ok_or_else(|| wants(format!("plain text of 1 to {MAX_TEXT} characters")))?;
                if redact::would_mask(text) {
                    return Err(Refused(format!(
                        "{} holds what looks like a secret, so nothing was written; a secret goes in the vault",
                        self.name
                    )));
                }
                Ok(Value::from(text))
            }
            FieldType::Number => {
                let fits = value.as_number().is_some_and(|number| {
                    number.to_string().len() <= MAX_NUMBER
                        && number.as_f64().is_some_and(|n| n.abs() <= LARGEST)
                });
                let unit = self.unit.as_deref().map(|unit| format!(" in {unit}"));
                fits.then(|| value.clone())
                    .ok_or_else(|| wants(format!("a number{}", unit.unwrap_or_default())))
            }
            FieldType::Boolean => value
                .is_boolean()
                .then(|| value.clone())
                .ok_or_else(|| wants("true or false".to_owned())),
            FieldType::Date => value
                .as_str()
                .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
                .map(|date| Value::from(date.to_string()))
                .ok_or_else(|| wants("a date such as 2026-01-31".to_owned())),
        }
    }
}

/// A name the caller made up, short and on one line whatever it holds.
fn quoted(name: &str) -> String {
    format!("{:?}", name.chars().take(60).collect::<String>())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn walk() -> Contract {
        Contract::parse(json!({"title": "Walk", "fields": [
            {"name": "route", "type": "text", "required": true},
            {"name": "distance", "type": "number", "required": true, "unit": "km", "total": true},
            {"name": "alone", "type": "boolean"},
            {"name": "planned", "type": "date"},
        ]}))
        .unwrap()
    }

    fn accept(given: Value) -> Result<Value, String> {
        let kept = walk().accept(given.as_object().unwrap());
        kept.map(Value::Object)
            .map_err(|refused| refused.to_string())
    }

    #[test]
    fn a_value_outside_the_contract_is_refused_in_one_line_that_names_its_field() {
        for (given, field) in [
            (json!({"route": "Pier", "distance": "3 km"}), "distance"),
            (json!({"route": 7}), "route"),
            (json!({"route": " "}), "route"),
            (json!({"alone": "yes"}), "alone"),
            (json!({"planned": "tomorrow"}), "planned"),
            (
                json!({"route": "Pier", "distance_total": 9}),
                "distance_total",
            ),
            (json!({"route": "Pier", "a\nb": 9}), "a\\nb"),
            (json!({"distance": 1e300}), "distance"),
        ] {
            let refused = accept(given).unwrap_err();
            assert!(
                refused.contains(field) && !refused.contains('\n'),
                "{refused}"
            );
        }
        let secret = format!("ghp_{}", "a1B2c3".repeat(6));
        let refused = accept(json!({"route": secret})).unwrap_err();
        assert!(refused.starts_with("route") && !refused.contains(&secret));
    }

    #[test]
    fn an_unknown_value_is_kept_as_null_and_an_optional_one_left_out_is_not_kept() {
        assert_eq!(
            accept(json!({"planned": null, "distance": 0})).unwrap(),
            json!({"route": null, "distance": 0, "planned": null})
        );
    }

    #[test]
    fn a_contract_that_cannot_hold_is_refused() {
        let field = |more: Value| {
            let mut field = json!({"name": "a", "type": "number"});
            field
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            field
        };
        for fields in [
            json!([]),
            json!([field(json!({})), field(json!({}))]),
            json!([field(json!({"name": "Total Energy"}))]),
            json!([field(json!({"type": "picture"}))]),
            json!([field(json!({"type": "text", "unit": "kg"}))]),
            json!([field(json!({"type": "date", "total": true}))]),
            json!([field(json!({"unit": ""}))]),
            json!([field(json!({"formula": "a + 1"}))]),
        ] {
            let contract = json!({"title": "T", "fields": fields});
            assert!(Contract::parse(contract.clone()).is_err(), "{contract}");
        }
    }
}
