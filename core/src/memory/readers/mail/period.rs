use super::{
    Call, LABELS, MessageFetch, MessageList, Profile, Reader, http_client, is_shared_message,
};
use crate::memory::readers::{MAX_CALLS_PER_PASS, ReadError};
use crate::permissions::secrets::Secret;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;

type Interval = (DateTime<Utc>, DateTime<Utc>);

#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<Mutex<HashMap<Interval, Cursor>>>);

#[derive(Clone, Default)]
struct Cursor {
    excluded: HashSet<String>,
    label: usize,
    next: Option<String>,
    pages: HashSet<String>,
    pending: Vec<String>,
    seen: HashSet<String>,
    total: i64,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Count {
    Pending,
    Complete(i64),
}

pub(crate) struct Mailbox<'a> {
    reader: Reader<'a>,
    account: String,
    shared: Vec<String>,
}

impl Reader<'_> {
    async fn identity(&mut self) -> Result<String, ReadError> {
        let profile = self
            .get::<Profile>(Call::Profile)
            .await?
            .ok_or_else(|| ReadError::decode("missing profile"))?;
        Ok(profile.email_address.trim().to_ascii_lowercase())
    }
}

impl<'a> Mailbox<'a> {
    pub(crate) async fn open(
        base: &'a str,
        token: &'a Secret,
        shared: &[String],
    ) -> Result<Self, ReadError> {
        let mut reader = Reader {
            client: http_client()?,
            base,
            token,
            calls: 0,
            max_calls: MAX_CALLS_PER_PASS,
        };
        let account = reader.identity().await?;
        let shared: Vec<_> = shared
            .iter()
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .collect();
        if account.is_empty() || shared.contains(&account) {
            return Err(ReadError::decode("unverified mailbox"));
        }
        Ok(Self {
            reader,
            account,
            shared,
        })
    }

    pub(crate) fn account(&self) -> &str {
        &self.account
    }

    pub(crate) async fn probe(mut self) -> Result<(), ReadError> {
        self.reader
            .get::<MessageList>(Call::Probe)
            .await?
            .ok_or_else(incomplete)?
            .page()?;
        self.confirm().await
    }

    async fn confirm(&mut self) -> Result<(), ReadError> {
        if self.reader.identity().await? != self.account {
            return Err(ReadError::decode("mail account changed"));
        }
        Ok(())
    }

    pub(crate) async fn count(
        mut self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        excluded: &HashSet<String>,
        progress: &Progress,
    ) -> Option<Result<Count, ReadError>> {
        let key = (start, end);
        let mut cursor = progress
            .0
            .lock()
            .await
            .get(&key)
            .cloned()
            .filter(|c| c.excluded == *excluded)
            .unwrap_or_else(|| Cursor {
                excluded: excluded.clone(),
                ..Default::default()
            });
        // The stored cursor stays until this read is confirmed, so a cancelled read resumes from it.
        let result = self.range(start, end, &mut cursor).await;
        let confirmed = self.confirm().await;
        let mut stored = progress.0.lock().await;
        if confirmed.is_ok() && matches!(result, Ok(Count::Pending)) {
            stored.insert(key, cursor);
        } else {
            stored.remove(&key);
        }
        confirmed.ok()?;
        Some(result)
    }

    async fn range(
        &mut self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        cursor: &mut Cursor,
    ) -> Result<Count, ReadError> {
        if start >= end {
            return Err(incomplete());
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        while let Some(&label) = LABELS.get(cursor.label) {
            // Leave the final call for the profile check, including on a partial pass.
            if self.reader.calls + 1 >= self.reader.max_calls
                || tokio::time::Instant::now() >= deadline
            {
                return Ok(Count::Pending);
            }
            if cursor.pending.is_empty() {
                let page = self
                    .reader
                    .get::<MessageList>(Call::ListMessages {
                        label,
                        after: Some(start.timestamp()),
                        before: end.timestamp(),
                        page_token: cursor.next.take(),
                    })
                    .await?
                    .ok_or_else(incomplete)?;
                if page.next_page_token.as_deref() == Some("")
                    || (page.messages.is_none()
                        && (page.estimate != Some(0) || page.next_page_token.is_some()))
                {
                    return Err(incomplete());
                }
                let (messages, next) = page.page()?;
                if let Some(token) = &next
                    && !cursor.pages.insert(token.clone())
                {
                    return Err(incomplete());
                }
                cursor.next = next;
                for message in messages {
                    let id = message.id;
                    if id.is_empty()
                        || !id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                    {
                        return Err(incomplete());
                    }
                    if cursor.seen.insert(id.clone()) {
                        cursor.pending.push(id)
                    }
                }
                cursor.pending.reverse();
            } else if let Some(id) = cursor.pending.pop()
                && self
                    .included(id, label, start, end, &cursor.excluded)
                    .await?
            {
                cursor.total += 1;
            }
            if cursor.pending.is_empty() && cursor.next.is_none() {
                cursor.label += 1;
                cursor.pages.clear();
            }
        }
        Ok(Count::Complete(cursor.total))
    }

    async fn included(
        &mut self,
        id: String,
        label: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        excluded: &HashSet<String>,
    ) -> Result<bool, ReadError> {
        let MessageFetch::Found(mail) = self.reader.get_message(id.clone()).await? else {
            return Err(incomplete());
        };
        if mail.id != id {
            return Err(incomplete());
        }
        let when = mail
            .internal_date
            .as_deref()
            .and_then(|v| v.parse().ok())
            .and_then(DateTime::from_timestamp_millis)
            .ok_or_else(incomplete)?;
        if !(start..end).contains(&when)
            || excluded.contains(
                mail.thread_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&id),
            )
        {
            return Ok(false);
        }
        let headers = &mail.payload.as_ref().ok_or_else(incomplete)?.headers;
        if !mail.label_ids.iter().any(|v| v == label) {
            return Err(incomplete());
        }
        if is_shared_message(headers, &self.shared)
            || mail
                .label_ids
                .iter()
                .any(|v| self.shared.iter().any(|s| v.eq_ignore_ascii_case(s)))
        {
            return Ok(false);
        }

        Ok(true)
    }
}

fn incomplete() -> ReadError {
    ReadError::decode("incomplete mail period")
}

#[cfg(test)]
mod tests;
