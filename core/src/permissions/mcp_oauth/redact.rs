use std::sync::Mutex;

use serde_json::Value;

use crate::permissions::redact;

/// Holds secret values and their encoded variants through the last diagnostic of a flow or refresh.
#[derive(Default)]
pub struct SecretMasker {
    variants: Mutex<Vec<String>>,
}

impl SecretMasker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a secret value along with its JSON-escaped and URL-encoded forms.
    pub fn register(&self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let mut expanded = expand_variants(secret);
        let mut guard = self.variants.lock().expect("masker lock");
        guard.append(&mut expanded);
        guard.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        guard.dedup();
    }

    pub fn register_opt(&self, secret: Option<&str>) {
        if let Some(s) = secret {
            self.register(s);
        }
    }

    /// Masks all registered secret variants (longest first) and standard secret patterns.
    pub fn mask(&self, text: &str) -> String {
        let snapshot = self.variants.lock().expect("masker lock").clone();
        let after_exact = redact::exact(&snapshot, text);
        redact::stored(&after_exact)
    }

    /// Returns a snapshot of all registered variants (longest first) for card/log masking.
    pub fn variants(&self) -> Vec<String> {
        self.variants.lock().expect("masker lock").clone()
    }
}

/// Expands a secret into raw, JSON-escaped, and URL-encoded forms (both `+` and `%20` for space).
pub fn expand_variants(secret: &str) -> Vec<String> {
    if secret.is_empty() {
        return Vec::new();
    }
    let mut out = vec![secret.to_owned()];

    let json = Value::from(secret).to_string();
    if json.len() >= 2 {
        out.push(json[1..json.len() - 1].to_owned());
    }

    let form_encoded: String = url::form_urlencoded::byte_serialize(secret.as_bytes()).collect();
    out.push(form_encoded.clone());

    let pct_upper = percent_encode(secret.as_bytes(), true);
    let pct_lower = percent_encode(secret.as_bytes(), false);
    out.push(pct_upper);
    out.push(pct_lower);

    out.retain(|s| !s.is_empty());
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    out.dedup();
    out
}

fn percent_encode(bytes: &[u8], upper: bool) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if upper {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_raw_json_escaped_and_url_encoded_variants() {
        let masker = SecretMasker::new();
        let old_tok = "tok/old+val\"line\n1";
        let new_tok = "tok/new&val=2 space";
        let code = "auth/code?x=9&y=0";
        masker.register(old_tok);
        masker.register(new_tok);
        masker.register(code);

        let json_old = {
            let s = Value::from(old_tok).to_string();
            s[1..s.len() - 1].to_owned()
        };
        let url_new: String = url::form_urlencoded::byte_serialize(new_tok.as_bytes()).collect();
        let pct_code = percent_encode(code.as_bytes(), true);

        let raw_error = format!(
            "exchange failed: old={old_tok} json_old={json_old} new={new_tok} url_new={url_new} code={code} pct_code={pct_code}"
        );
        let masked = masker.mask(&raw_error);
        for needle in [old_tok, &json_old, new_tok, &url_new, code, &pct_code] {
            assert!(
                !masked.contains(needle),
                "leaked variant {needle:?} in {masked:?}"
            );
        }
    }
}
