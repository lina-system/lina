// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What changed between two snapshots of a thread, in the terms of a list that keeps its place.

use std::{collections::HashMap, ops::Range};

use crate::source::MessageId;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// In order, with rows that stay between them: an older page and a new message can come at once.
    pub splices: Vec<Splice>,
    /// Rows of the new snapshot that stay but may have another height.
    pub resized: Vec<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Splice {
    /// Rows of the old snapshot that `count` new rows take the place of.
    pub replaced: Range<usize>,
    pub count: usize,
}

pub fn compare<T: AsRef<MessageId> + PartialEq>(old: &[T], new: &[T]) -> Change {
    let places: HashMap<_, _> = old.iter().enumerate().map(|(row, held)| (held.as_ref(), row)).collect();
    let mut change = Change::default();
    // The first row of each snapshot that is not dealt with yet.
    let (mut before, mut after) = (0, 0);
    for (row, message) in new.iter().enumerate() {
        // One that moved down past a row that stays counts as new.
        let Some(&held) = places.get(message.as_ref()).filter(|&&held| held >= before) else {
            continue;
        };
        let moved = change.splice(before..held, row - after);
        // Whether a row shows its author depends on the row above it.
        if moved || old[held] != *message {
            change.resized.push(row);
        }
        (before, after) = (held + 1, row + 1);
    }
    change.splice(before..old.len(), new.len() - after);
    change
}

impl Change {
    /// Says whether there was anything to splice.
    fn splice(&mut self, replaced: Range<usize>, count: usize) -> bool {
        let any = !replaced.is_empty() || count > 0;
        if any {
            self.splices.push(Splice { replaced, count });
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Author, Message};

    fn messages(ids_and_texts: &[(&'static str, &'static str)]) -> Vec<Message> {
        ids_and_texts
            .iter()
            .map(|&(id, text)| Message {
                id: MessageId(id.into()),
                author: Author::Agent,
                text: text.into(),
                time: "09:00".into(),
            })
            .collect()
    }

    #[test]
    fn a_growing_reply_and_a_new_message_keep_the_reply_in_place() {
        let old = messages(&[("1", "a"), ("2", "b")]);
        let new = messages(&[("1", "a"), ("2", "b and more"), ("3", "c")]);
        let expected = Change {
            splices: vec![Splice {
                replaced: 2..2,
                count: 1,
            }],
            resized: vec![1],
        };
        assert_eq!(compare(&old, &new), expected);
    }

    #[test]
    fn older_messages_are_inserted_above() {
        let old = messages(&[("3", "c"), ("4", "d")]);
        let new = messages(&[("1", "a"), ("2", "b"), ("3", "c"), ("4", "d")]);
        let expected = Change {
            splices: vec![Splice {
                replaced: 0..0,
                count: 2,
            }],
            resized: vec![2],
        };
        assert_eq!(compare(&old, &new), expected);
    }

    #[test]
    fn rows_between_an_older_page_and_a_new_message_stay() {
        let old = messages(&[("3", "c"), ("4", "d")]);
        let new = messages(&[("1", "a"), ("2", "b"), ("3", "c"), ("4", "d"), ("5", "e")]);
        let expected = Change {
            splices: vec![
                Splice {
                    replaced: 0..0,
                    count: 2,
                },
                Splice {
                    replaced: 2..2,
                    count: 1,
                },
            ],
            resized: vec![2],
        };
        assert_eq!(compare(&old, &new), expected);
    }

    #[test]
    fn a_removed_message_takes_only_its_row() {
        let old = messages(&[("1", "a"), ("2", "b"), ("3", "c")]);
        let new = messages(&[("1", "a"), ("3", "c")]);
        let gone = Splice {
            replaced: 1..2,
            count: 0,
        };
        assert_eq!(compare(&old, &new).splices, [gone]);
        assert_eq!(compare(&old, &old).resized, Vec::<usize>::new());
    }
}
