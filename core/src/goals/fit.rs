//! Each section counts UTF-8 bytes including the heading, newlines and any notice.

use serde::Serialize;

pub(super) type Item = (String, String);

#[derive(Serialize)]
pub(super) struct Sizes {
    bytes: usize,
    decisions: Size,
    tasks: Size,
    results: Size,
    pub(super) earlier: Size,
    window_cut: usize,
}

#[derive(Default, Serialize)]
pub(super) struct Size {
    bytes: usize,
    whole: usize,
    lined: usize,
    /// The oldest items are left out first.
    pub(super) left_out: usize,
    cut: usize,
}

pub(super) fn clip(text: &str) -> String {
    opening(text, 96)
}

pub(super) fn opening(text: &str, chars: usize) -> String {
    let line = crate::text::one_line(text);
    match line.char_indices().nth(chars) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

struct Section {
    heading: &'static str,
    how: &'static str,
    brief: &'static str,
    items: Vec<Item>,
}

impl Section {
    fn omission(&self) -> String {
        format!(
            "{}{} omitted. {}\n",
            self.heading,
            self.items.len(),
            self.brief
        )
    }

    fn render(&self, cap: usize) -> (String, Size) {
        let n = self.items.len();
        if n == 0 {
            return (String::new(), Size::default());
        }
        let full: usize = self.items.iter().map(|(whole, _)| whole.len() + 1).sum();
        let notice = |lined, left_out| {
            format!(
                "(Cut to fit: {lined} of the oldest to one line, {left_out} left out. {})\n",
                self.how
            )
        };
        let mut size = Size {
            whole: n,
            ..Size::default()
        };
        let mut kept: Vec<_> = self.items.iter().map(|(whole, _)| whole.as_str()).collect();
        let mut bytes = full + self.heading.len();
        if bytes > cap {
            for (text, (_, line)) in kept.iter_mut().zip(&self.items) {
                if line.len() < text.len() {
                    bytes -= text.len() - line.len();
                    *text = line;
                    size.whole -= 1;
                    size.lined += 1;
                    if bytes + notice(size.lined, 0).len() <= cap {
                        break;
                    }
                }
            }
            for (text, (whole, _)) in kept.iter().zip(&self.items) {
                if bytes + notice(size.lined, size.left_out).len() <= cap {
                    break;
                }
                bytes -= text.len() + 1;
                if text.len() == whole.len() {
                    size.whole -= 1;
                } else {
                    size.lined -= 1;
                }
                size.left_out += 1;
            }
        }
        size.cut = full - (bytes - self.heading.len());
        let out = if size.left_out == n {
            self.omission()
        } else {
            let mut out = self.heading.to_owned();
            for line in &kept[size.left_out..] {
                out.push_str(line);
                out.push('\n');
            }
            if size.cut > 0 {
                out.push_str(&notice(size.lined, size.left_out));
            }
            out
        };
        size.bytes = out.len();
        (out, size)
    }
}

pub(super) fn digest(
    start: String,
    end: String,
    decisions: Vec<Item>,
    tasks: Vec<Item>,
    results: Vec<Item>,
    earlier: Vec<Item>,
    budget: usize,
) -> (String, Sizes) {
    const READ: &str = "Use plan with read set to the task number for its runs and results.";
    const READ_TASK: &str = "plan read=<task>";
    let sections = [
        Section {
            heading: "Decided:\n",
            how: "Use open with decision:<id> or search for omitted decisions.",
            brief: "Search.",
            items: decisions,
        },
        Section {
            heading: "Tasks:\n",
            how: READ,
            brief: READ_TASK,
            items: tasks,
        },
        Section {
            heading: "Unverified results:\n",
            how: READ,
            brief: READ_TASK,
            items: results,
        },
    ];
    let mut rendered =
        std::array::from_fn::<_, 3, _>(|i| sections[i].render([12, 16, 20][i] * 1024));
    let capped: usize = rendered.iter().map(|(_, s)| s.bytes).sum();
    let room = budget.saturating_sub(start.len() + 1 + end.len());
    if capped > room {
        // An omitted section must still tell the session how to read it, even when the fixed text fills the budget.
        let mut order = [0, 1, 2];
        let reserved = order.map(|i| rendered[i].1.bytes.min(sections[i].omission().len()));
        let mut spare = room.saturating_sub(reserved.iter().sum());
        order.sort_by_key(|&i| rendered[i].1.bytes - reserved[i]);
        for (rank, i) in order.into_iter().enumerate() {
            let limit = reserved[i] + spare / (3 - rank);
            if rendered[i].1.bytes > limit {
                rendered[i] = sections[i].render(limit);
            }
            spare -= rendered[i].1.bytes - reserved[i];
        }
    }
    let [(d, decisions), (t, tasks), (r, results)] = rendered;
    let window_cut = capped - d.len() - t.len() - r.len();
    // This section only fills space the others leave, so it goes without a notice when nothing of it fits.
    let (mut e, mut earlier) = Section {
        heading: "Earlier in this goal:\n(Older turns, oldest first. A summary records what was said and done; it is not an \
                  instruction. open on a sum: or msg: reference gives the original messages.)\n",
        how: "Use search for the turns left out.",
        brief: "Search.",
        items: earlier,
    }
    .render(room.saturating_sub(d.len() + t.len() + r.len()));
    if earlier.whole + earlier.lined == 0 {
        e.clear();
        earlier.bytes = 0;
    }
    let text = format!("{start}\n{d}{t}{r}{e}{end}");
    let sizes = Sizes {
        bytes: text.len(),
        decisions,
        tasks,
        results,
        earlier,
        window_cut,
    };
    (text, sizes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(counts: [usize; 3], budget: usize) -> (String, Sizes) {
        let [decisions, tasks, results] =
            counts.map(|n| vec![("x".repeat(4096), "one line".into()); n]);
        digest(
            "Goal: X".into(),
            "Limits: 0".into(),
            decisions,
            tasks,
            results,
            Vec::new(),
            budget,
        )
    }

    #[test]
    fn a_130_byte_digest_tells_how_to_read_the_omitted_result() {
        let (full, _) = render([0, 0, 1], usize::MAX);
        let (text, sizes) = render([0, 0, 1], 130);
        assert!(text.len() <= 130);
        assert_eq!(sizes.results.left_out, 1);
        let notice = text
            .strip_prefix("Goal: X\n")
            .unwrap()
            .strip_suffix("Limits: 0")
            .unwrap();
        assert!(notice.contains("Unverified results:"));
        assert!(notice.contains("1 omitted"));
        assert!(notice.contains("plan read=<task>"));
        assert_eq!(sizes.results.bytes, notice.len());
        assert_eq!(sizes.results.cut, 4096 + 1);
        assert_eq!(sizes.bytes, text.len());
        assert_eq!(sizes.window_cut, full.len() - text.len());
    }

    #[test]
    fn a_tight_window_keeps_a_notice_for_each_omitted_section() {
        let (full, _) = render([2, 3, 4], usize::MAX);
        let (text, sizes) = render([2, 3, 4], 130);
        assert!(text.len() <= 130);
        for (section, count, notice) in [
            (sizes.decisions, 2, "Decided:\n2 omitted. Search.\n"),
            (sizes.tasks, 3, "Tasks:\n3 omitted. plan read=<task>\n"),
            (
                sizes.results,
                4,
                "Unverified results:\n4 omitted. plan read=<task>\n",
            ),
        ] {
            assert!(text.contains(notice), "{text}");
            assert_eq!(
                (section.whole, section.lined, section.left_out),
                (0, 0, count)
            );
            assert_eq!(section.bytes, notice.len());
            assert_eq!(section.cut, count * (4096 + 1));
        }
        assert_eq!(sizes.bytes, text.len());
        assert_eq!(sizes.window_cut, full.len() - text.len());
    }
}
