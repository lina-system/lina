//! How much of a report a person sees without opening a fold (lina#69).

/// Five minutes of reading on a phone.
pub(super) const VISIBLE_MAX: usize = 8_000;

struct Fence {
    mark: char,
    len: usize,
    holds: Holds,
}

#[derive(PartialEq)]
enum Holds {
    Fold,
    /// Its lines are markdown of their own, so a fold inside it is closed too.
    Callout,
    Text,
}

/// The characters of the markdown outside every `lina:fold` block, the fence lines left out.
/// `toolbox/skills/report-document/scripts/check.mjs` counts the same way, held to it by `length-cases.json`.
pub(super) fn visible(body: &str) -> usize {
    let mut open: Vec<Fence> = Vec::new();
    let mut count = 0;
    for line in body.lines() {
        let fence = fence(line);
        let inside = open.last();
        if let (Some(top), Some((mark, len, ""))) = (inside, &fence)
            && top.mark == *mark
            && top.len <= *len
        {
            open.pop();
            continue;
        }
        let opaque = inside.is_some_and(|top| top.holds != Holds::Callout);
        if let (false, Some((mark, len, info))) = (opaque, fence) {
            open.push(Fence {
                mark,
                len,
                holds: match info.split_whitespace().next() {
                    Some("lina:fold") => Holds::Fold,
                    Some("lina:callout") => Holds::Callout,
                    _ => Holds::Text,
                },
            });
            continue;
        }
        if !inside.is_some_and(|top| top.holds == Holds::Fold) {
            count += line.chars().count();
        }
    }
    count
}

/// The mark, the length and the info of a line that opens or closes fenced code.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let text = line.trim_start_matches(' ');
    let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = text.trim_start_matches(mark);
    let len = text.len() - info.len();
    let fenced = line.len() - text.len() <= 3 && len >= 3 && !(mark == '`' && info.contains('`'));
    fenced.then(|| (mark, len, info.trim()))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::visible;

    #[test]
    fn a_fold_hides_its_text_and_every_other_block_shows_it() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../../toolbox/skills/report-document/scripts/length-cases.json"
        ))
        .unwrap();
        for case in cases {
            let body = case["body"].as_str().unwrap();
            assert_eq!(visible(body) as u64, case["visible"], "{}", case["name"]);
        }
    }
}
