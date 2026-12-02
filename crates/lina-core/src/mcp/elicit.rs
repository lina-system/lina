//! The form of an MCP elicitation as questions to the person: one per property of the server's requested schema, and
//! the rules that make each answer the property's value.

use serde_json::{Number, Value};

/// One property of a form, as the person is asked it.
pub(super) struct Field {
    pub(super) name: String,
    pub(super) question: String,
    /// The answers offered; when there are any, only these fit.
    pub(super) choices: Vec<String>,
    kind: String,
    required: bool,
}

/// Why a form ends declined: an answer that is empty for a required property or does not fit it.
#[derive(Debug, PartialEq)]
pub(super) struct Unfit;

/// The fields of `params.requestedSchema`, in the schema's order, each asking `params.message` first.
pub(super) fn fields(params: &Value) -> Vec<Field> {
    let message = params["message"].as_str().unwrap_or_default();
    let schema = &params["requestedSchema"];
    let required: Vec<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, property)| {
            let kind = property["type"].as_str().unwrap_or("string").to_owned();
            let mut question = format!("{message}\n{}", property["title"].as_str().unwrap_or(name));
            if let Some(description) = property["description"].as_str() {
                question.push_str(&format!(": {description}"));
            }
            let choices = match property["enum"].as_array() {
                Some(allowed) => allowed
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                None if kind == "boolean" => vec!["yes".to_owned(), "no".to_owned()],
                None => Vec::new(),
            };
            Field {
                name: name.clone(),
                question,
                choices,
                required: required.contains(&name.as_str()),
                kind,
            }
        })
        .collect()
}

impl Field {
    /// The property's value for this answer, or None when an empty answer skips a property the form does not require.
    pub(super) fn value(&self, answer: &str) -> Result<Option<Value>, Unfit> {
        let answer = answer.trim();
        if answer.is_empty() {
            return if self.required { Err(Unfit) } else { Ok(None) };
        }
        if !self.choices.is_empty() && !self.choices.iter().any(|choice| choice == answer) {
            return Err(Unfit);
        }
        let value = match self.kind.as_str() {
            "integer" => answer.parse::<i64>().map(Value::from).map_err(|_| Unfit)?,
            "number" => answer
                .parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .map(Value::Number)
                .ok_or(Unfit)?,
            "boolean" => Value::Bool(answer == "yes"),
            _ => Value::String(answer.to_owned()),
        };
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The one field of a form whose only property is this one, named `p`.
    fn field(property: Value, required: bool) -> Field {
        let required = if required { json!(["p"]) } else { json!([]) };
        let params = json!({"message": "m", "requestedSchema": {
            "type": "object", "properties": {"p": property}, "required": required}});
        fields(&params).pop().unwrap()
    }

    #[test]
    fn each_type_makes_its_own_value_and_an_unfit_answer_is_refused() {
        let integer = field(json!({"type": "integer"}), false);
        let number = field(json!({"type": "number"}), false);
        let boolean = field(json!({"type": "boolean"}), false);
        let string = field(json!({"type": "string"}), false);

        assert_eq!(integer.value("42"), Ok(Some(json!(42))));
        assert_eq!(integer.value("4.2"), Err(Unfit));
        assert_eq!(number.value("4.5"), Ok(Some(json!(4.5))));
        assert_eq!(number.value("NaN"), Err(Unfit));
        assert_eq!(boolean.choices, ["yes", "no"]);
        assert_eq!(boolean.value("no"), Ok(Some(json!(false))));
        assert_eq!(boolean.value("maybe"), Err(Unfit));
        assert_eq!(string.value("4.5"), Ok(Some(json!("4.5"))));
    }

    #[test]
    fn an_enum_admits_only_its_strings() {
        let room = field(json!({"type": "string", "enum": ["A", "B"]}), true);

        assert_eq!(room.choices, ["A", "B"]);
        assert_eq!(room.value("B"), Ok(Some(json!("B"))));
        assert_eq!(room.value("C"), Err(Unfit));
    }
}
