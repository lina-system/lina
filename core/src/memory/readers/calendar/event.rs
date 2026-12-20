use std::str::FromStr as _;

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::Deserialize;

use super::exceptions::{Cancellation, Change};
use crate::memory::keep::channels::ChannelMessage;
use crate::memory::readers::ReadError;

const CHANNEL: &str = "calendar";
const SENDER: &str = "events";
const CANCELLED: &str = "cancelled";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Event {
    id: String,
    status: Option<String>,
    recurring_event_id: Option<String>,
    original_start_time: Option<RawWhen>,
    updated: Option<String>,
    summary: Option<String>,
    location: Option<String>,
    description: Option<String>,
    start: Option<RawWhen>,
    end: Option<RawWhen>,
    #[serde(default)]
    recurrence: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWhen {
    date: Option<String>,
    date_time: Option<String>,
    time_zone: Option<String>,
}

enum When {
    Day(NaiveDate),
    At { at: DateTime<Utc>, zone: String },
}

impl Event {
    pub(super) fn missing_from_snapshot(calendar: &str, id: String) -> Change {
        Change {
            message: Self::row(calendar, id, DateTime::UNIX_EPOCH, "unavailable".to_owned()),
            cancellation: None,
        }
    }

    pub(super) fn message(
        self,
        calendar: &str,
        zone: Tz,
        now: DateTime<Utc>,
    ) -> Result<Change, ReadError> {
        if self.id.trim().is_empty() {
            return Err(bad("event id is blank"));
        }
        let updated = self
            .updated
            .as_deref()
            .map(|u| {
                DateTime::parse_from_rfc3339(u)
                    .map(|t| t.with_timezone(&Utc).min(now))
                    .map_err(|_| bad("event updated is not an RFC 3339 time"))
            })
            .transpose()?;
        let (ts, text, cancellation) = if self.status.as_deref() == Some(CANCELLED) {
            let cancellation = match (self.recurring_event_id, self.original_start_time) {
                (None, None) => None,
                (Some(series), Some(start)) if !series.trim().is_empty() && series != self.id => {
                    Some(Cancellation {
                        series,
                        start: start.original()?,
                    })
                }
                _ => return Err(bad("incomplete recurring cancellation")),
            };
            let text = cancellation
                .as_ref()
                .map_or_else(|| CANCELLED.to_owned(), Cancellation::label);
            (updated.unwrap_or(DateTime::UNIX_EPOCH), text, cancellation)
        } else {
            let ts = updated.ok_or_else(|| bad("event updated is missing"))?;
            (ts, self.text(zone)?, None)
        };
        Ok(Change {
            message: Self::row(calendar, self.id, ts, text),
            cancellation,
        })
    }

    pub(super) fn row(
        calendar: &str,
        id: String,
        ts: DateTime<Utc>,
        text: String,
    ) -> ChannelMessage {
        ChannelMessage {
            channel: CHANNEL.to_owned(),
            account: calendar.to_owned(),
            room: calendar.to_owned(),
            // Source quotes fall back to the room key, which can be an email address.
            room_name: Some("Calendar".to_owned()),
            id,
            sender: SENDER.to_owned(),
            sender_name: None,
            sender_phone: None,
            sender_mail: None,
            ts: ts.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            text,
            attachments: Vec::new(),
        }
    }

    fn text(&self, zone: Tz) -> Result<String, ReadError> {
        let start = self
            .start
            .as_ref()
            .ok_or_else(|| bad("event start is missing"))?
            .parse()?;
        let end = self
            .end
            .as_ref()
            .ok_or_else(|| bad("event end is missing"))?
            .parse()?;
        let head = match (&start, &end) {
            (When::Day(from), When::Day(to)) if to > from => {
                format!("{from} until {to} all day in {zone}, end exclusive")
            }
            (
                When::At {
                    at: from,
                    zone: from_zone,
                },
                When::At {
                    at: to,
                    zone: to_zone,
                },
            ) if to >= from => {
                let local = |t: &DateTime<Utc>| t.with_timezone(&zone).format("%Y-%m-%d %H:%M");
                let origin = if from_zone == to_zone {
                    format!("original zone {from_zone}")
                } else {
                    format!("original zones {from_zone} to {to_zone}")
                };
                format!(
                    "{} until {} {}, end exclusive, {origin}",
                    local(from),
                    local(to),
                    zone.name()
                )
            }
            _ => return Err(bad("event start and end are not a range")),
        };
        let mut lines = vec![head];
        let fields = [
            ("summary", &self.summary),
            ("location", &self.location),
            ("description", &self.description),
        ];
        for (label, value) in fields {
            if let Some(value) = value.as_deref().filter(|v| !v.trim().is_empty()) {
                lines.push(format!("{label}: {value}"));
            }
        }
        lines.extend(
            self.recurrence
                .iter()
                .map(|rule| format!("recurrence: {rule}")),
        );
        Ok(lines.join("\n"))
    }
}

impl RawWhen {
    fn original(self) -> Result<String, ReadError> {
        self.parse()?;
        match (self.date, self.date_time, self.time_zone) {
            (Some(day), _, _) => Ok(day),
            (_, Some(time), Some(zone)) => Ok(format!("{time} ({zone})")),
            (_, Some(time), None) => Ok(time),
            _ => Err(bad("missing occurrence time")),
        }
    }

    fn parse(&self) -> Result<When, ReadError> {
        let named = self
            .time_zone
            .as_deref()
            .map(|z| Tz::from_str(z).map_err(|_| bad("event time zone is not an IANA zone")))
            .transpose()?;
        match (self.date.as_deref(), self.date_time.as_deref()) {
            (Some(day), None) => day
                .parse()
                .map(When::Day)
                .map_err(|_| bad("event date is not YYYY-MM-DD")),
            (None, Some(time)) => match DateTime::parse_from_rfc3339(time) {
                Ok(at) => Ok(When::At {
                    at: at.with_timezone(&Utc),
                    zone: named.map_or_else(|| at.offset().to_string(), |z| z.name().to_owned()),
                }),
                Err(_) => {
                    let named = named.ok_or_else(|| bad("event dateTime has no offset or zone"))?;
                    let naive: NaiveDateTime = time
                        .parse()
                        .map_err(|_| bad("event dateTime is not an ISO 8601 time"))?;
                    let at = named
                        .from_local_datetime(&naive)
                        .single()
                        .ok_or_else(|| bad("event dateTime does not exist in its zone"))?;
                    Ok(When::At {
                        at: at.with_timezone(&Utc),
                        zone: named.name().to_owned(),
                    })
                }
            },
            _ => Err(bad("event time needs exactly one of date and dateTime")),
        }
    }
}

fn bad(rule: &'static str) -> ReadError {
    ReadError::decode(rule)
}
