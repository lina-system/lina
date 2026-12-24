// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What changed between two snapshots of a thread, in the terms of a list that keeps its place.

use std::ops::Range;

use crate::source::MessageId;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Rows of the old snapshot that `count` new rows take the place of.
    pub replaced: Range<usize>,
    pub count: usize,
    /// Rows of the new snapshot that stay but may have another height.
    pub resized: Vec<usize>,
}

pub fn compare<T: AsRef<MessageId> + PartialEq>(old: &[T], new: &[T]) -> Change {
    let same_id = |(old, new): &(&T, &T)| old.as_ref() == new.as_ref();
    let head = old.iter().zip(new).take_while(same_id).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(same_id)
        .count();
    let count = new.len() - head - tail;
    let replaced = head..old.len() - tail;

    let kept = (0..head)
        .map(|row| (row, row))
        .chain((0..tail).map(|row| (replaced.end + row, head + count + row)));
    let mut resized: Vec<_> = kept
        .filter(|&(before, after)| old[before] != new[after])
        .map(|(_, after)| after)
        .collect();
    // Whether a row shows its author depends on the row above it.
    let below = head + count;
    if below < new.len() && below > 0 && replaced.len() + count > 0 && !resized.contains(&below) {
        resized.push(below);
    }
    Change {
        replaced,
        count,
        resized,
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
            replaced: 2..2,
            count: 1,
            resized: vec![1],
        };
        assert_eq!(compare(&old, &new), expected);
    }

    #[test]
    fn older_messages_are_inserted_above() {
        let old = messages(&[("3", "c"), ("4", "d")]);
        let new = messages(&[("1", "a"), ("2", "b"), ("3", "c"), ("4", "d")]);
        let expected = Change {
            replaced: 0..0,
            count: 2,
            resized: vec![2],
        };
        assert_eq!(compare(&old, &new), expected);
    }

    #[test]
    fn a_removed_message_takes_only_its_row() {
        let old = messages(&[("1", "a"), ("2", "b"), ("3", "c")]);
        let new = messages(&[("1", "a"), ("3", "c")]);
        let change = compare(&old, &new);
        assert_eq!((change.replaced, change.count), (1..2, 0));
        assert_eq!(compare(&old, &old).resized, Vec::<usize>::new());
    }
}
