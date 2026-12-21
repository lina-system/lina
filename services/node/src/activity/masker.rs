use super::Secret;
use lina_core::goals::contract::activity::privacy;
use lina_core::permissions::redact;

pub(super) struct Masker {
    needles: Vec<(usize, Vec<u8>)>,
    items: Vec<String>,
    pub(super) longest: usize,
}

impl Masker {
    pub(super) fn new(secrets: Vec<Secret>) -> Self {
        let mut needles = Vec::new();
        let mut items = Vec::new();
        for (n, Secret { item, value }) in secrets.into_iter().enumerate() {
            items.push(item);
            if value.is_empty() {
                continue;
            }
            // Text that shows non-UTF-8 bytes shows them as U+FFFD, so the lossy form is a second way to see the value.
            let lossy = String::from_utf8_lossy(&value).into_owned();
            let shown = lossy.chars().filter(|c| *c != '\u{fffd}').count();
            if std::str::from_utf8(&value).is_err() && shown >= 4 {
                needles.push((n, lossy.into_bytes()));
            }
            for printed in crate::secrets::spellings(&value) {
                needles.push((n, printed));
            }
        }
        needles.sort_by_key(|(_, bytes)| std::cmp::Reverse(bytes.len()));
        let longest = needles.first().map_or(0, |(_, bytes)| bytes.len());
        Self {
            needles,
            items,
            longest,
        }
    }

    fn exact(&self, text: &str, keep_partial: bool) -> String {
        let mut exact = redact::Exact::labelled(
            self.needles
                .iter()
                .map(|(_, value)| (value.clone(), redact::SECRET.as_bytes().to_vec())),
        );
        let mut bytes = exact.push(text.as_bytes());
        if keep_partial {
            bytes.extend(exact.end());
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub(super) fn mask(&self, text: &str) -> String {
        privacy::masked(&self.exact(text, true))
    }

    pub(super) fn holds(&self, hay: &[u8]) -> Option<&str> {
        self.needles
            .iter()
            .find(|(_, needle)| hay.windows(needle.len()).any(|w| w == needle.as_slice()))
            .map(|(n, _)| self.items[*n].as_str())
    }

    pub(super) fn stream(&self, text: &str, finished: bool) -> String {
        let raw = self.exact(text, false);
        let mut cut = raw.len();
        if let Some(open) = raw[..cut]
            .rfind("-----BEGIN ")
            .filter(|&at| !raw[at..cut].contains("-----END "))
        {
            cut = open;
        }
        if finished {
            return privacy::masked(&raw[..cut]);
        }
        let mut head = &raw[..cut];
        loop {
            let end = head.rfind(char::is_whitespace).map_or(0, |at| {
                at + head[at..].chars().next().map_or(1, char::len_utf8)
            });
            head = &head[..end];
            if !head.trim_end().ends_with(|c: char| c.is_ascii_digit()) {
                return privacy::masked(&head[..end]);
            }
            head = head.trim_end();
        }
    }
}
