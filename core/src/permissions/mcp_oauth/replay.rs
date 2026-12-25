use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::sync::Arc;

use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Nonce, Payload},
};
use axum::{
    body::{Body, Bytes},
    http::StatusCode,
};
use futures_util::{StreamExt, stream};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::spawn_blocking,
};

use crate::crypto::domain::Domain;

const BLOCK: usize = 256 * 1024;
const SEALED: usize = BLOCK + 16;
const ACTIVE_REQUESTS: usize = 64;

pub(super) struct Budget {
    requests: Arc<Semaphore>,
    blocks: Arc<Semaphore>,
    capacity: usize,
}

impl Budget {
    pub(super) fn new() -> Self {
        Self::with_capacity((crate::artifacts::STAGING_LIMIT / SEALED as u64) as usize)
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            requests: Arc::new(Semaphore::new(ACTIVE_REQUESTS)),
            blocks: Arc::new(Semaphore::new(capacity)),
            capacity,
        }
    }
}

pub(super) struct Replay {
    first: Bytes,
    tail: Option<Arc<Spill>>,
    _slot: Arc<OwnedSemaphorePermit>,
}

impl Replay {
    pub(super) async fn receive(body: Body, budget: &Budget) -> Result<Self, StatusCode> {
        let slot = budget
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let slot = Arc::new(slot);
        let mut stream = body.into_data_stream();
        let mut first = Vec::new();
        let mut block = Vec::new();
        let mut spill = None;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
            let n = chunk.len().min(BLOCK - first.len());
            first.extend_from_slice(&chunk[..n]);
            let mut rest = &chunk[n..];
            while !rest.is_empty() {
                let n = rest.len().min(BLOCK - block.len());
                block.extend_from_slice(&rest[..n]);
                rest = &rest[n..];
                if block.len() == BLOCK {
                    spill = Some(
                        Spill::append(spill, std::mem::take(&mut block), budget, &slot).await?,
                    );
                }
            }
        }
        if !block.is_empty() {
            spill = Some(Spill::append(spill, block, budget, &slot).await?);
        }
        Ok(Self {
            first: first.into(),
            tail: spill.map(Arc::new),
            _slot: slot,
        })
    }

    pub(super) fn request_id_from_first_block(&self) -> serde_json::Value {
        use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
        use serde_json::Value;
        struct Id<'a>(&'a mut Value);
        impl<'de> Visitor<'de> for Id<'_> {
            type Value = ();
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON-RPC request")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
                while let Some(key) = map.next_key::<String>()? {
                    if key == "id" {
                        *self.0 = map.next_value()?;
                        break;
                    }
                    map.next_value::<IgnoredAny>()?;
                }
                Ok(())
            }
        }
        let mut id = Value::Null;
        let _ = serde_json::Deserializer::from_slice(&self.first).deserialize_map(Id(&mut id));
        id
    }

    pub(super) fn attach(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let Some(tail) = &self.tail else {
            return if self.first.is_empty() {
                req
            } else {
                req.body(self.first.clone())
            };
        };
        let first = self.first.clone();
        let chunks = stream::try_unfold((tail.clone(), 0), |(file, offset)| async move {
            if offset == file.len {
                return Ok::<_, io::Error>(None);
            }
            let (file, bytes) = spawn_blocking(move || {
                let bytes = file.read(offset)?;
                Ok::<_, io::Error>((file, bytes))
            })
            .await??;
            let next = offset + bytes.len() as u64;
            Ok(Some((bytes, (file, next))))
        });
        let stream = stream::once(async move { Ok(first) }).chain(chunks);
        req.header("content-length", self.first.len() as u64 + tail.len)
            .body(reqwest::Body::wrap_stream(stream))
    }
}

struct Spill {
    file: File,
    cipher: Aes256Gcm,
    len: u64,
    reserved: OwnedSemaphorePermit,
    _slot: Arc<OwnedSemaphorePermit>,
}

impl Spill {
    fn new(reserved: OwnedSemaphorePermit, slot: Arc<OwnedSemaphorePermit>) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("lina-mcp-{}", uuid::Uuid::new_v4()));
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        std::fs::remove_file(path)?;
        let mut key = aes_gcm::Key::<Aes256Gcm>::default();
        getrandom::fill(&mut key).map_err(|_| io::Error::other("temporary key unavailable"))?;
        Ok(Self {
            file,
            cipher: Aes256Gcm::new(&key),
            len: 0,
            reserved,
            _slot: slot,
        })
    }

    fn nonce(offset: u64) -> Nonce<Aes256Gcm> {
        let mut nonce = Nonce::<Aes256Gcm>::default();
        nonce[..8].copy_from_slice(&offset.to_be_bytes());
        nonce
    }

    fn payload(msg: &[u8]) -> Payload<'_, '_> {
        Payload {
            msg,
            aad: Domain::McpReplay.as_bytes(),
        }
    }

    async fn append(
        previous: Option<Self>,
        data: Vec<u8>,
        budget: &Budget,
        slot: &Arc<OwnedSemaphorePermit>,
    ) -> Result<Self, StatusCode> {
        let slot = slot.clone();
        let capacity = budget.capacity;
        let blocks = budget.blocks.clone();
        let permit = blocks
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)?;
        spawn_blocking(move || {
            let mut spool = match previous {
                Some(mut file) => {
                    file.reserved.merge(permit);
                    file
                }
                None => Self::new(permit, slot)?,
            };
            assert!(spool.len.is_multiple_of(BLOCK as u64));
            let space = rustix::fs::fstatvfs(&spool.file)?;
            let outstanding = (capacity - blocks.available_permits()) as u64 * SEALED as u64;
            if space.f_bavail.saturating_mul(space.f_frsize) < outstanding * 2 {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            let sealed = spool
                .cipher
                .encrypt(&Self::nonce(spool.len), Self::payload(&data))
                .map_err(|_| io::Error::other("temporary encryption failed"))?;
            spool.file.write_all(&sealed)?;
            spool.len += data.len() as u64;
            Ok(spool)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)
    }

    fn read(&self, offset: u64) -> io::Result<Bytes> {
        let n = (self.len - offset).min(BLOCK as u64) as usize;
        let mut sealed = vec![0; n + 16];
        self.file
            .read_exact_at(&mut sealed, offset / BLOCK as u64 * SEALED as u64)?;
        self.cipher
            .decrypt(&Self::nonce(offset), Self::payload(&sealed))
            .map(Bytes::from)
            .map_err(|_| io::Error::other("temporary decryption failed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[tokio::test]
    async fn a_block_sealed_for_another_purpose_is_refused() {
        let budget = Budget::with_capacity(2);
        let body = Body::from(vec![b'x'; BLOCK * 2]);
        let held = Replay::receive(body, &budget).await.unwrap();
        let spill = held.tail.as_ref().unwrap();
        for (domain, read) in [(Domain::McpReplay, true), (Domain::EnvelopeBody, false)] {
            let payload = Payload {
                msg: &[b'y'; BLOCK],
                aad: domain.as_bytes(),
            };
            let sealed = spill.cipher.encrypt(&Spill::nonce(0), payload).unwrap();
            spill.file.write_all_at(&sealed, 0).unwrap();
            assert_eq!(spill.read(0).is_ok(), read, "{domain:?}");
        }
    }

    #[tokio::test]
    async fn cancellation_and_storage_pressure_release_private_replay_space() {
        let budget = Budget::with_capacity(2);
        let full = || Body::from(vec![b'x'; BLOCK * 2]);
        let held = Replay::receive(full(), &budget).await.unwrap();
        let file = &held.tail.as_ref().unwrap().file;
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.nlink(), 0);
        assert_eq!(metadata.mode() & 0o077, 0);
        let mut bytes = [0; 32];
        file.read_exact_at(&mut bytes, 0).unwrap();
        assert_ne!(bytes, [b'x'; 32]);
        let oversized = Body::from(vec![b'x'; BLOCK * 3]);
        assert!(matches!(
            Replay::receive(oversized, &budget).await,
            Err(StatusCode::INSUFFICIENT_STORAGE)
        ));
        assert_eq!(budget.blocks.available_permits(), 1);
        let (started, waiting) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(full().into_data_stream().chain(stream::once(async move {
            started.send(()).unwrap();
            std::future::pending().await
        })));
        tokio::select! {
            _ = Replay::receive(body,&budget) => panic!("unfinished body returned"),
            ready = waiting => ready.unwrap(),
        }
        assert_eq!(budget.blocks.available_permits(), 1);
        drop(held);
        assert_eq!(budget.blocks.available_permits(), 2);
        assert_eq!(budget.requests.available_permits(), ACTIVE_REQUESTS);
        let broken = Body::from_stream(full().into_data_stream().chain(stream::once(async {
            Err::<Bytes, _>(axum::Error::new(io::Error::from(
                io::ErrorKind::UnexpectedEof,
            )))
        })));
        assert!(matches!(
            Replay::receive(broken, &budget).await,
            Err(StatusCode::BAD_REQUEST)
        ));
        assert_eq!(budget.blocks.available_permits(), 2);
        let mut request = br#"{"jsonrpc":"2.0","id":17,"params":{"text":""#.to_vec();
        request.resize(BLOCK * 2, b'x');
        request.extend_from_slice(br#""}}"#);
        let retry = Replay::receive(Body::from(request), &budget).await.unwrap();
        assert_eq!(retry.request_id_from_first_block(), 17);
        let uploading = retry.attach(crate::http_client::new().post("http://127.0.0.1/"));
        drop(retry);
        assert_eq!(budget.requests.available_permits(), ACTIVE_REQUESTS - 1);
        drop(uploading);
        assert_eq!(budget.requests.available_permits(), ACTIVE_REQUESTS);
        assert_eq!(budget.blocks.available_permits(), 2);
    }
}
