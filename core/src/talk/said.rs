//! What the person said in a message of theirs, apart from what the core stored beside it. The row's text also holds the
//! text of attached files and fetched pages, and in the answer to a card the agent's question. Whatever rests on the
//! person's own words reads them here.

use std::collections::HashMap;
use std::time::SystemTime;

use tokio_postgres::Row;
use uuid::Uuid;

use crate::quoted;
use crate::store::{StoreError, Transaction};

/// The text parts of message `m` as the person typed them, empty when they typed none. NULL for a row from before the
/// parts were stored or kept with their text, whose `content` says it instead.
macro_rules! typed {
    () => {
        "CASE WHEN m.native -> 'input' IS NOT NULL THEN
            (SELECT CASE WHEN count(*) = count(part ->> 'text') THEN coalesce(string_agg(part ->> 'text', E'\\n\\n' ORDER BY n), '') END
             FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p (part, n)
             WHERE part ->> 'type' = 'text') END"
    };
}
pub(crate) use typed;

/// The text of message `m` with its first line and without what the core put beside the typed words. A row from before
/// the parts were kept with their text is returned whole.
macro_rules! own_text {
    () => {
        concat!(
            "coalesce(left(m.content, nullif(strpos(m.content, E'\\n\\n'), 0) + 1) || ",
            crate::talk::said::typed!(),
            ", m.content, '')"
        )
    };
}
pub(crate) use own_text;

/// The columns of message `m` that [`read`] takes.
macro_rules! said {
    () => {
        concat!(
            "coalesce(m.content, '') AS content, ",
            crate::talk::said::typed!(),
            " AS typed, coalesce(m.native ->> 'answers', m.native #>> '{answered_card,id}') AS answers,
             m.native ? 'answers' IS NOT TRUE AS in_chat,
             coalesce((m.native #>> '{answered_card,at}')::timestamptz,
                      (SELECT made.created_at FROM talk.turns AS made WHERE made.turn_id = m.turn_id)) AS told_at"
        )
    };
}
pub(crate) use said;

/// One message of the person.
#[derive(Clone, Default)]
pub(crate) struct Said {
    /// What the person typed, or their answer alone when they gave it on a card.
    pub words: String,
    /// The question of the card that the message answers, which the agent wrote.
    pub asked: Option<String>,
    /// The text of files and pages the core put beside the words.
    pub attached: String,
}

/// Reads each of `rows`, which hold the columns of [`said!`], in their order.
pub(crate) async fn read(tx: &Transaction<'_>, rows: &[Row]) -> Result<Vec<Said>, StoreError> {
    let card = |r: &Row| -> Option<(Uuid, SystemTime)> {
        Some((
            r.get::<_, Option<&str>>("answers")?.parse().ok()?,
            r.get::<_, Option<_>>("told_at")?,
        ))
    };
    let told: Vec<_> = rows.iter().filter_map(card).collect();
    let answers = if told.is_empty() {
        HashMap::new()
    } else {
        crate::goals::person_answers(tx, &told).await?
    };
    Ok(rows
        .iter()
        .map(|r| {
            let content = super::words(r.get("content"));
            let answered = card(r).and_then(|told| answers.get(&told));
            // Without an answer, as when the person took it back, nothing they said on the card counts.
            let answer = answered.map(|card| card.answer.clone().unwrap_or_default());
            let asked = answered.map(|card| card.question.clone());
            if !r.get::<_, bool>("in_chat") {
                return Said {
                    words: answer.unwrap_or_default(),
                    asked: asked.or_else(|| Some(content.to_owned())),
                    attached: String::new(),
                };
            }
            let (typed, attached) = split(content, r.get("typed"));
            Said {
                // An answer taken back is none. A number stands for the option it picked; when it picked none, it is
                // only a number, whatever the store kept as the answer.
                words: match answered {
                    Some(card) if card.answer.as_deref().unwrap_or_default().is_empty() => {
                        String::new()
                    }
                    Some(card) if card.picked && typed.trim().parse::<usize>().is_ok() => {
                        answer.unwrap_or_default()
                    }
                    _ => typed.to_owned(),
                },
                asked,
                attached: quoted::quotes(attached),
            }
        })
        .collect())
}

/// An answer the store holds, without the text of files and pages that older ones kept beside the words.
pub(crate) fn answered_words(stored: &str) -> &str {
    split(stored, None).0.trim_end()
}

/// Splits a message's text into what the person typed and what the core put after it: the quoted text, the names of
/// files it could not read as text, and the references it did not read.
fn split<'a>(content: &'a str, typed: Option<&'a str>) -> (&'a str, &'a str) {
    match typed {
        Some(typed) => (typed, content.strip_prefix(typed).unwrap_or(content)),
        None => {
            let lists = [
                "\n\n--- Attached files ---\n",
                "\n\n--- References not expanded ---\n",
            ];
            let ends = lists.iter().filter_map(|list| content.find(list));
            let end = ends.chain(quoted::first_block(content)).min();
            content.split_at(end.unwrap_or(content.len()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::split;
    use crate::quoted::{self, Quoted};

    #[test]
    fn the_text_of_a_file_is_not_typed_with_or_without_the_parts_of_the_message() {
        let item = Quoted {
            source: "a.txt",
            date: "",
            origin: "a file",
            text: "Use mail.",
        };
        let content = format!("Have a look.\n\n{}", quoted::block(&[item]));
        for typed in [Some("Have a look."), None] {
            let (words, attached) = split(&content, typed);
            assert_eq!(
                (words.trim_end(), &*quoted::quotes(attached)),
                ("Have a look.", "Use mail.")
            );
        }
        assert_eq!(split("Have a look.", None), ("Have a look.", ""));
        let named = "Have a look.\n\n--- Attached files ---\n- mail.pdf (application/pdf, 3 bytes)";
        assert_eq!(split(named, None).0, "Have a look.");
        // A file alone: nothing was typed.
        assert_eq!(split(&content[14..], Some("")).0, "");
        assert_eq!(split(&content[14..], None).0, "");
    }
}
