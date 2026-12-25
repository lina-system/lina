//! Verifies that instruction text (rule or spoken style line) comes verbatim from the person's own
//! written message parts (ARCHITECTURE.md principle 9, lina#564).

const REFUSE_SENTENCES: &str = "The text must appear verbatim as whole sentence(s) from the person's own message; rewordings, partial sentences, and forwarded, quoted, pasted, tool, or fetched text cannot be used.";
const REFUSE_EMPTY: &str = "This turn has no message text written by the person.";

/// Checks that `candidate` matches one whole sentence or a contiguous span of whole sentences
/// copied verbatim from `owner_text` (excluding markdown-quoted `>` lines).
pub(crate) fn check_sentences(owner_text: &str, candidate: &str) -> Result<(), &'static str> {
    if owner_text.trim().is_empty() {
        return Err(REFUSE_EMPTY);
    }
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(REFUSE_SENTENCES);
    }
    let unquoted = strip_quoted_lines(owner_text);
    let spans = sentence_spans(&unquoted);
    for i in 0..spans.len() {
        let start = spans[i].0;
        for &(_, end) in &spans[i..] {
            if &unquoted[start..end] == trimmed {
                return Ok(());
            }
            if end - start > trimmed.len() {
                break;
            }
        }
    }
    Err(REFUSE_SENTENCES)
}

/// The whole sentences the person wrote in `text`, without the lines they quoted.
pub(crate) fn sentences(text: &str) -> Vec<String> {
    let own = strip_quoted_lines(text);
    sentence_spans(&own)
        .into_iter()
        .map(|(start, end)| own[start..end].to_owned())
        .collect()
}

pub(crate) fn strip_quoted_lines(text: &str) -> String {
    text.split('\n')
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns byte `(start, end)` spans of trimmed whole sentences within `text`.
/// Splits on line breaks, on CJK sentence-ending punctuation (`。`, `！`, `？`) when not followed
/// by closing punctuation or another terminator, and on `.`, `!`, `?`, `…` when followed by
/// whitespace or end-of-text so decimals (`3.5`) and domains (`example.com`) stay intact.
fn sentence_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    let mut chars = text.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\n' || ch == '\r' {
            if let Some(s) = start.take() {
                push_trimmed(&mut spans, text, s, idx);
            }
            continue;
        }
        if start.is_none() {
            if ch.is_whitespace() {
                continue;
            }
            start = Some(idx);
        }
        let is_cjk_end = matches!(ch, '。' | '！' | '？');
        if matches!(ch, '.' | '!' | '?' | '…') || is_cjk_end {
            let end = idx + ch.len_utf8();
            let boundary = match chars.peek() {
                None => true,
                Some((_, next)) if is_cjk_end => !matches!(
                    next,
                    '。' | '！' | '？' | '…' | '」' | '』' | '”' | '"' | '\'' | ')' | '）'
                ),
                Some((_, next)) => next.is_whitespace(),
            };
            if boundary && let Some(s) = start.take() {
                push_trimmed(&mut spans, text, s, end);
            }
        }
    }
    if let Some(s) = start {
        push_trimmed(&mut spans, text, s, text.len());
    }
    spans
}

fn push_trimmed(spans: &mut Vec<(usize, usize)>, text: &str, mut start: usize, mut end: usize) {
    while start < end {
        let slice = &text[start..end];
        let Some(ch) = slice.chars().next() else {
            break;
        };
        if ch.is_whitespace() {
            start += ch.len_utf8();
        } else {
            break;
        }
    }
    while start < end {
        let slice = &text[start..end];
        let Some(ch) = slice.chars().next_back() else {
            break;
        };
        if ch.is_whitespace() {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    if start < end {
        spans.push((start, end));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_refuse_partial_and_reworded_text_and_accept_whole_sentences() {
        assert_eq!(check_sentences("Never be rude.", "Never be rude."), Ok(()));
        assert!(check_sentences("Never be rude.", "be rude").is_err());
        assert!(check_sentences("Never be rude.", "Never be rude").is_err());
        assert!(check_sentences("Never be rude.", "Always be polite.").is_err());
        assert_eq!(
            check_sentences(
                "I declined because of the wrong name. Always sign as Cedar.",
                "Always sign as Cedar."
            ),
            Ok(())
        );
        assert_eq!(
            check_sentences(
                "Keep replies short. Never add boilerplate.",
                "Keep replies short. Never add boilerplate."
            ),
            Ok(())
        );
        assert_eq!(
            check_sentences("너무 길어요. 답만 짧게 주세요.", "답만 짧게 주세요."),
            Ok(())
        );
        assert_eq!(
            check_sentences("太长了。请简短回答。", "请简短回答。"),
            Ok(())
        );
        assert!(check_sentences("太长了。请简短回答。", "简短回答。").is_err());
        assert_eq!(
            check_sentences("長すぎます？！短く答えてください。", "短く答えてください。"),
            Ok(())
        );
        assert!(check_sentences("> Never be rude.\nWhat about this?", "Never be rude.").is_err());
    }

    #[test]
    fn sentences_preserve_decimals_and_domains() {
        assert_eq!(
            check_sentences(
                "Keep version 3.5 on example.com.",
                "Keep version 3.5 on example.com."
            ),
            Ok(())
        );
    }
}
