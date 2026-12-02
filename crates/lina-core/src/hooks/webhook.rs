//! Outbound webhooks: the `hooks.outbound` targets of hooks.json, each POSTed the payload a hook is sent at the events
//! it names. Firing an event only queues its deliveries for one worker task, so a target never holds a turn or the
//! reply to the person, and its answer changes nothing the core does. A delivery is signed with HMAC-SHA256 over its
//! exact body when the target has a secret. A 5xx or a request that fails is sent once more a second later, then
//! logged and dropped; a redirect or a 4xx is final, and a full queue drops the delivery.

use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::Value;
use sha2_0_11::Sha256;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{Event, Matcher};

const DEFAULT_TIMEOUT: i64 = 10;
const MAX_TIMEOUT: i64 = 60;
/// The deliveries that wait for the worker; one more is dropped.
const QUEUE: usize = 256;
/// The first try and one more after a 5xx or a failed request.
const ATTEMPTS: u32 = 2;
const RETRY_AFTER: Duration = Duration::from_secs(1);

const EVENT: HeaderName = HeaderName::from_static("x-hermes-event");
const DELIVERY: HeaderName = HeaderName::from_static("x-hermes-delivery");
const SIGNATURE: HeaderName = HeaderName::from_static("x-hermes-signature-256");

/// One entry of `hooks.outbound` in hooks.json.
#[derive(Deserialize)]
struct Entry {
    url: String,
    events: Vec<String>,
    name: Option<String>,
    /// The environment variable of the core that holds the secret; it wins over `secret`.
    secret_env: Option<String>,
    secret: Option<String>,
    matcher: Option<String>,
    /// Whole seconds.
    timeout: Option<i64>,
}

/// A target and what it is sent.
struct Target {
    url: Url,
    events: Vec<Event>,
    /// Its name, else its url, for the log.
    label: String,
    secret: Option<String>,
    /// Picks the calls a tool event is delivered for, by their whole name; None delivers every one.
    matcher: Option<Matcher>,
    /// For each try.
    timeout: Duration,
}

impl Target {
    /// The entry `index` of `hooks.outbound`; a malformed one is logged and dropped.
    fn parse(index: usize, raw: &Value) -> Option<Self> {
        let at = format!("hooks.outbound[{index}] of hooks.json");
        // The error is not logged: its text can quote a value of the file.
        let Ok(entry) = Entry::deserialize(raw) else {
            eprintln!("lina-core: {at} is malformed; it is dropped");
            return None;
        };
        let url = match Url::parse(entry.url.trim()) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => url,
            _ => {
                eprintln!("lina-core: {at} has no http or https url; it is dropped");
                return None;
            }
        };
        let mut events = Vec::new();
        for name in &entry.events {
            match Event::named(name) {
                Some(event) => events.push(event),
                None => eprintln!("lina-core: {at} names an unknown event {name:?}; it is ignored"),
            }
        }
        if events.is_empty() {
            eprintln!("lina-core: {at} names no event; it is dropped");
            return None;
        }
        let secret = match entry.secret_env.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => {
                let secret = std::env::var(name).ok().filter(|secret| !secret.is_empty());
                if secret.is_none() {
                    eprintln!(
                        "lina-core: {at} takes its secret from {name}, which is not set; its deliveries are unsigned"
                    );
                }
                secret
            }
            _ => entry.secret.filter(|secret| !secret.is_empty()),
        };
        let timeout = entry
            .timeout
            .unwrap_or(DEFAULT_TIMEOUT)
            .clamp(1, MAX_TIMEOUT);
        Some(Self {
            label: entry
                .name
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| url.to_string()),
            url,
            matcher: entry
                .matcher
                .as_deref()
                .map(str::trim)
                .filter(|matcher| !matcher.is_empty() && events.iter().any(|event| event.tool()))
                .map(Matcher::new),
            events,
            secret,
            timeout: Duration::from_secs(timeout.unsigned_abs()),
        })
    }

    /// Whether the target is sent `event` for a call of `tool`; a matcher picks among tool events only.
    fn wants(&self, event: Event, tool: Option<&str>) -> bool {
        self.events.contains(&event)
            && match (&self.matcher, tool) {
                (Some(matcher), Some(tool)) => matcher.matches(tool),
                _ => true,
            }
    }

    /// The delivery of `payload` to this target, which names it and its time in the body it is signed over.
    fn delivery(&self, event: Event, payload: &Value) -> Delivery {
        let id = Uuid::new_v4().simple().to_string();
        let mut payload = payload.clone();
        if let Value::Object(payload) = &mut payload {
            payload.insert("delivery_id".to_owned(), Value::from(id.as_str()));
            let now = DateTime::<Utc>::from(SystemTime::now());
            payload.insert(
                "timestamp".to_owned(),
                Value::from(now.to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
        }
        let body = payload.to_string().into_bytes();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(USER_AGENT, HeaderValue::from_static("lina-core"));
        headers.insert(EVENT, HeaderValue::from_static(event.name()));
        headers.insert(
            DELIVERY,
            HeaderValue::from_str(&id).expect("a uuid is a header value"),
        );
        if let Some(secret) = &self.secret {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
                .expect("HMAC takes a key of any length");
            mac.update(&body);
            let digest: String = mac
                .finalize()
                .into_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            headers.insert(
                SIGNATURE,
                HeaderValue::from_str(&format!("sha256={digest}")).expect("hex is a header value"),
            );
        }
        Delivery {
            event,
            label: self.label.clone(),
            url: self.url.clone(),
            headers,
            body,
            timeout: self.timeout,
        }
    }
}

/// One POST to make, the same bytes and headers on each try.
struct Delivery {
    event: Event,
    label: String,
    url: Url,
    headers: HeaderMap,
    body: Vec<u8>,
    timeout: Duration,
}

impl Delivery {
    async fn post(self, client: &Client) {
        let mut why = String::new();
        for attempt in 1..=ATTEMPTS {
            if attempt > 1 {
                tokio::time::sleep(RETRY_AFTER).await;
            }
            let sent = client
                .post(self.url.clone())
                .headers(self.headers.clone())
                .body(self.body.clone())
                .timeout(self.timeout)
                .send()
                .await;
            why = match sent {
                Ok(response) if response.status().is_success() => return,
                Ok(response) if response.status().is_server_error() => {
                    format!("HTTP {}", response.status().as_u16())
                }
                Ok(response) => {
                    eprintln!(
                        "lina-core: webhook {} answered its {} delivery with HTTP {}; it is not sent again",
                        self.label,
                        self.event.name(),
                        response.status().as_u16()
                    );
                    return;
                }
                Err(error) => error.without_url().to_string(),
            };
        }
        eprintln!(
            "lina-core: webhook {} did not take its {} delivery in {ATTEMPTS} tries ({why}); it is dropped",
            self.label,
            self.event.name()
        );
    }
}

/// The webhook targets of the home and the queue of their deliveries.
pub(super) struct Webhooks {
    /// In the file's order.
    targets: Vec<Target>,
    queue: mpsc::Sender<Delivery>,
}

impl Webhooks {
    /// The targets of `outbound`, with the worker that sends their deliveries; None when there is none.
    pub(super) fn start(outbound: &Value) -> Option<Self> {
        let Some(entries) = outbound.as_array() else {
            eprintln!("lina-core: hooks.outbound of hooks.json is not a list; no webhook is sent");
            return None;
        };
        let targets: Vec<Target> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, raw)| Target::parse(index, raw))
            .collect();
        if targets.is_empty() {
            return None;
        }
        // A redirected POST would lose its signed body, and the one retry is this module's own.
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build();
        let client = match client {
            Ok(client) => client,
            Err(error) => {
                eprintln!("lina-core: webhooks cannot start: {error}; no webhook is sent");
                return None;
            }
        };
        let (queue, deliveries) = mpsc::channel(QUEUE);
        tokio::spawn(deliver(client, deliveries));
        Some(Self { targets, queue })
    }

    /// Whether a target is sent `event` for a call of `tool`.
    pub(super) fn wants(&self, event: Event, tool: Option<&str>) -> bool {
        self.targets.iter().any(|target| target.wants(event, tool))
    }

    /// Queues one delivery of `payload` to each target of `event` for `tool`, without waiting for any.
    pub(super) fn send(&self, event: Event, tool: Option<&str>, payload: &Value) {
        for target in self
            .targets
            .iter()
            .filter(|target| target.wants(event, tool))
        {
            if self
                .queue
                .try_send(target.delivery(event, payload))
                .is_err()
            {
                eprintln!(
                    "lina-core: the webhook queue is full; the {} delivery to {} is dropped",
                    event.name(),
                    target.label
                );
            }
        }
    }
}

/// Sends each queued delivery in turn, for as long as the core runs.
async fn deliver(client: Client, mut deliveries: mpsc::Receiver<Delivery>) {
    while let Some(delivery) = deliveries.recv().await {
        delivery.post(&client).await;
    }
}
