//! The form of an MCP elicitation as questions to the person: one per property of the server's requested schema, and
//! the rules that make each answer the property's value.

use serde_json::{Number, Value};

/// One property of a form, as the person is asked it.
pub(super) struct Field {
    pub(super) name: String,
    pub(super) question: String,
    /// The answers offered; when there are any, only these fit.
    choices: Vec<String>,
    /// Whether the choices are the server's `enum`, and so may hold a secret; else they are the client's own.
    listed: bool,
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
            // A boolean is asked as yes or no, whatever else its schema lists.
            let allowed = property["enum"].as_array().filter(|_| kind != "boolean");
            let listed = allowed.is_some();
            let choices = match allowed {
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
                listed,
                required: required.contains(&name.as_str()),
                kind,
            }
        })
        .collect()
}

impl Field {
    /// The choices as the person is shown them: the server's through `mask`, the client's own as they are.
    pub(super) fn shown(&self, mask: impl Fn(&str) -> String) -> Vec<String> {
        self.choices
            .iter()
            .map(|choice| {
                if self.listed {
                    mask(choice)
                } else {
                    choice.clone()
                }
            })
            .collect()
    }

    /// The answer as the server listed it: a pick of a choice shown through `mask` is the choice itself, and a pick that
    /// two different choices are shown as is `Unfit`. Any other answer is itself.
    pub(super) fn picked(
        &self,
        answer: &str,
        mask: impl Fn(&str) -> String,
    ) -> Result<String, Unfit> {
        let shown = self.shown(mask);
        let answer = fitted(answer, &shown);
        let mut picks = shown
            .iter()
            .zip(&self.choices)
            .filter(|(shown, _)| *shown == answer)
            .map(|(_, choice)| choice);
        let Some(pick) = picks.next() else {
            return Ok(answer.to_owned());
        };
        if picks.any(|other| other != pick) {
            return Err(Unfit);
        }
        Ok(pick.clone())
    }

    /// The property's value for this answer, or None when an empty answer skips a property the form does not require.
    pub(super) fn value(&self, answer: &str) -> Result<Option<Value>, Unfit> {
        let answer = fitted(answer, &self.choices);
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

/// The answer as it is compared: a pick comes back exactly as its choice, spaces and all; anything else is typed, and
/// is trimmed.
fn fitted<'a>(answer: &'a str, choices: &[String]) -> &'a str {
    if choices.iter().any(|choice| choice == answer) {
        answer
    } else {
        answer.trim()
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

    /// A mask that hides each of these words.
    fn hiding(words: &'static [&'static str]) -> impl Fn(&str) -> String {
        move |text| {
            words
                .iter()
                .fold(text.to_owned(), |text, word| text.replace(word, "*"))
        }
    }

    #[test]
    fn only_the_servers_choices_are_masked() {
        let boolean = field(json!({"type": "boolean"}), true);
        let room = field(json!({"type": "string", "enum": ["yes", "B"]}), true);
        let mask = hiding(&["yes", "no"]);

        assert_eq!(boolean.shown(&mask), ["yes", "no"]);
        assert_eq!(boolean.picked("no", &mask), Ok("no".to_owned()));
        assert_eq!(boolean.value("no"), Ok(Some(json!(false))));
        assert_eq!(room.shown(&mask), ["*", "B"]);
        assert_eq!(room.picked("*", &mask), Ok("yes".to_owned()));
    }

    #[test]
    fn a_boolean_is_yes_or_no_whatever_its_schema_lists() {
        let flag = field(json!({"type": "boolean", "enum": ["true", "false"]}), true);

        assert_eq!(flag.shown(str::to_owned), ["yes", "no"]);
        assert_eq!(flag.value("yes"), Ok(Some(json!(true))));
        assert_eq!(flag.value("true"), Err(Unfit));
    }

    #[test]
    fn a_pick_is_the_choice_it_was_shown_as_spaces_and_all() {
        let room = field(json!({"type": "string", "enum": [" B", "B"]}), true);

        let pick = room.picked(" B", str::to_owned).unwrap();

        assert_eq!(room.value(&pick), Ok(Some(json!(" B"))));
        assert_eq!(room.value(" B "), Ok(Some(json!("B"))));
    }

    #[test]
    fn a_pick_two_choices_are_shown_as_is_unfit() {
        let room = field(
            json!({"type": "string", "enum": ["key-1", "key-2", "A"]}),
            true,
        );
        let mask = hiding(&["key-1", "key-2"]);

        assert_eq!(room.shown(&mask), ["*", "*", "A"]);
        assert_eq!(room.picked("*", &mask), Err(Unfit));
        assert_eq!(room.picked(" A ", &mask), Ok("A".to_owned()));
    }

    #[test]
    fn an_enum_admits_only_its_strings() {
        let room = field(json!({"type": "string", "enum": ["A", "B"]}), true);

        assert_eq!(room.choices, ["A", "B"]);
        assert_eq!(room.value("B"), Ok(Some(json!("B"))));
        assert_eq!(room.value("C"), Err(Unfit));
    }
}
