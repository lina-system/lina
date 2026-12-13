//! Each section counts UTF-8 bytes including the heading, newlines and any notice.

use serde::Serialize;

pub(super) type Item = (String, String);

#[derive(Serialize)]
pub(super) struct Sizes {
    bytes: usize,
    decisions: Size,
    tasks: Size,
    results: Size,
    window_cut: usize,
}

#[derive(Default, Serialize)]
struct Size {
    bytes: usize,
    whole: usize,
    lined: usize,
    left_out: usize,
    cut: usize,
}

pub(super) fn clip(text: &str) -> String {
    let line = super::session::one_line(text);
    match line.char_indices().nth(96) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

struct Section {
    heading: &'static str,
    how: &'static str,
    items: Vec<Item>,
}

impl Section {
    fn render(&self, cap: usize) -> (String, Size) {
        let n = self.items.len();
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
        let mut out = String::new();
        if n > 0 {
            out.push_str(self.heading);
            for line in &kept[size.left_out..] {
                out.push_str(line);
                out.push('\n');
            }
            if size.cut > 0 {
                out.push_str(&notice(size.lined, size.left_out));
            }
            if out.len() > cap {
                out.clear();
            }
        }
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
    budget: usize,
) -> (String, Sizes) {
    const READ: &str = "Use plan with read set to the task number for its runs and results.";
    let sections = [
        Section {
            heading: "Decided:\n",
            how: "Use open with decision:<id> or search for omitted decisions.",
            items: decisions,
        },
        Section {
            heading: "Tasks:\n",
            how: READ,
            items: tasks,
        },
        Section {
            heading: "Unverified results:\n",
            how: READ,
            items: results,
        },
    ];
    let mut rendered =
        std::array::from_fn::<_, 3, _>(|i| sections[i].render([12, 16, 20][i] * 1024));
    let capped: usize = rendered.iter().map(|(_, s)| s.bytes).sum();
    let mut room = budget.saturating_sub(start.len() + 1 + end.len());
    if capped > room {
        // Keep short sections intact and share the remaining space among the longer ones.
        let mut order = [0, 1, 2];
        order.sort_by_key(|&i| rendered[i].1.bytes);
        for (rank, i) in order.into_iter().enumerate() {
            let limit = room / (3 - rank);
            if rendered[i].1.bytes > limit {
                rendered[i] = sections[i].render(limit);
            }
            room -= rendered[i].1.bytes;
        }
    }
    let [(d, decisions), (t, tasks), (r, results)] = rendered;
    let window_cut = capped - d.len() - t.len() - r.len();
    let text = format!("{start}\n{d}{t}{r}{end}");
    let sizes = Sizes {
        bytes: text.len(),
        decisions,
        tasks,
        results,
        window_cut,
    };
    (text, sizes)
}
