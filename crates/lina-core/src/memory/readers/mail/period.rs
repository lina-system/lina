use super::{
    Call, LABELS, MessageFetch, MessageList, Profile, Reader, http_client, is_shared_message,
};
use crate::memory::readers::{MAX_CALLS_PER_PASS, ReadError};
use crate::permissions::secrets::Secret;
use chrono::{DateTime, Utc};
use std::collections::HashSet;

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
    ) -> Option<Result<i64, ReadError>> {
        let result = self.range(start, end, excluded).await;
        self.confirm().await.ok()?;
        Some(result)
    }

    async fn range(
        &mut self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        excluded: &HashSet<String>,
    ) -> Result<i64, ReadError> {
        if start >= end {
            return Err(incomplete());
        }
        let mut seen = HashSet::new();
        let mut count = 0;
        for label in LABELS {
            let mut page_token = None;
            let mut pages = HashSet::new();
            loop {
                let page = self
                    .reader
                    .get::<MessageList>(Call::ListMessages {
                        label,
                        after: Some(start.timestamp()),
                        before: end.timestamp(),
                        page_token,
                    })
                    .await?
                    .ok_or_else(incomplete)?;
                if page.messages.is_none() || page.next_page_token.as_deref() == Some("") {
                    return Err(incomplete());
                }
                let (messages, next) = page.page()?;
                for message in messages {
                    let id = message.id;
                    if id.is_empty()
                        || !id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                    {
                        return Err(incomplete());
                    }
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    let MessageFetch::Found(mail) = self.reader.get_message(id.clone()).await?
                    else {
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
                        continue;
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
                        continue;
                    }
                    count += 1;
                }
                let Some(token) = next else {
                    break;
                };
                if !pages.insert(token.clone()) {
                    return Err(incomplete());
                }
                page_token = Some(token);
            }
        }
        Ok(count)
    }
}

fn incomplete() -> ReadError {
    ReadError::decode("incomplete mail period")
}

#[cfg(test)]
mod tests;
