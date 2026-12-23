//! The one envelope for data LINA encrypts at rest, and the rotation of its keys (docs/core/crypto.md).

use std::{future::Future, sync::Arc};

use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Nonce, Payload},
};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::domain::Domain;

/// No version is ever 0x7b: the older files in plain JSON begin with that byte.
const VERSION: u8 = 1;
/// AES-256-GCM for the body and for the wrapped data key.
const SUITE: u8 = 1;
const NONCE: usize = 12;
const KEY: usize = 32;
const TAG: usize = 16;
const WRAPPED: usize = NONCE + KEY + TAG;
const EPOCH_AT: usize = 2 + 16;
const NONCE_AT: usize = EPOCH_AT + 4;
const WRAPPED_AT: usize = NONCE_AT + NONCE;

/// The length of everything before the ciphertext.
pub const HEADER: usize = WRAPPED_AT + WRAPPED;

/// How often one wrapping key may be used, each `seal` and `rewrap` being one use: NIST SP 800-38D, section 8.3, for random
/// 96-bit nonces. Nothing here counts them. Whoever keeps the key rotates long before.
pub const USES_OF_A_KEY: u64 = 1 << 32;

/// Beyond version, suite and key, none says which field was wrong, and none carries an id, a key or a plaintext.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the key store is missing")]
    KeyStoreMissing,
    #[error("the key of this envelope is not in the key store")]
    UnknownKey,
    #[error("the envelope has an unknown version")]
    UnknownVersion,
    #[error("the envelope has an unknown suite")]
    UnknownSuite,
    #[error("the envelope is too short")]
    TooShort,
    #[error("the envelope does not belong here or was changed")]
    Refused,
    #[error("could not encrypt")]
    Encrypt,
    #[error("another key became the current one during the rotation")]
    Overtaken,
    #[error("an envelope still needs an older key")]
    StillNeeded,
}

/// Which key-encryption key wrapped a data key. It stands readable in the header. A name is never given to a second secret:
/// a rotation tells keys apart by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyName {
    pub id: Uuid,
    pub epoch: u32,
}

pub struct WrappingKey {
    name: KeyName,
    cipher: Aes256Gcm,
}

impl WrappingKey {
    pub fn new(name: KeyName, key: &[u8; KEY]) -> Self {
        Self {
            name,
            cipher: Aes256Gcm::new(key.into()),
        }
    }
}

/// The key-encryption keys of one owner. The current one need not have the highest epoch. A missing store is
/// [`Error::KeyStoreMissing`] and never a reason to make a key: that would hide the loss of everything sealed under the old
/// one. The first key comes from an explicit setup, after a check that no envelope exists.
pub trait Keys {
    /// The key new envelopes are sealed with.
    fn current(&self) -> Result<Arc<WrappingKey>, Error>;
    fn named(&self, name: KeyName) -> Result<Arc<WrappingKey>, Error>;
}

fn find(keys: &impl Keys, name: KeyName) -> Result<Arc<WrappingKey>, Error> {
    let key = keys.named(name)?;
    if key.name == name {
        Ok(key)
    } else {
        Err(Error::UnknownKey)
    }
}

/// What an envelope is for. A number never changes once something was sealed with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Area {
    VaultItem = 1,
    OauthGrant = 2,
    NodeState = 3,
    EndReport = 4,
    /// The root key of a vault, sealed under its recovery key (#2140).
    VaultRootKey = 5,
}

/// Where an envelope belongs. The envelope does not hold it: whoever opens one says what they expect. An older envelope put
/// back whole opens for whoever asks for its revision, so the current one has to be known from elsewhere.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    pub owner: &'a [u8],
    pub area: Area,
    pub object: &'a [u8],
    pub revision: u64,
}

/// An opened body, wiped when dropped. It has no `Debug`, so it cannot reach a log by accident.
pub struct Opened(Zeroizing<Vec<u8>>);

impl Opened {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

pub fn seal(keys: &impl Keys, place: Place<'_>, body: &[u8]) -> Result<Vec<u8>, Error> {
    let mut data_key = Zeroizing::new([0; KEY]);
    getrandom::fill(&mut *data_key).map_err(|_| Error::Encrypt)?;
    let (wrap_nonce, nonce) = (random()?, random()?);
    seal_with(&*keys.current()?, place, body, &data_key, wrap_nonce, nonce)
}

pub fn open(keys: &impl Keys, place: Place<'_>, envelope: &[u8]) -> Result<Opened, Error> {
    let (header, body) = Header::read(envelope)?;
    let data_key = header.unwrap(&*find(keys, header.key)?, place)?;
    decrypt(
        &Aes256Gcm::new((&*data_key).into()),
        header.nonce,
        body,
        &bound(Domain::EnvelopeBody, None, place),
    )
    .map(Opened)
}

/// The key that an envelope, or its header alone, says it is wrapped with. Nothing vouches for it: use it to search for what
/// a rotation left behind, never as proof. A name changed in the store hides its envelope from a rotation.
pub fn unauthenticated_key_name(envelope: &[u8]) -> Result<KeyName, Error> {
    Header::read(envelope).map(|(header, _)| header.key)
}

/// A header that wraps the same data key with the key `to`. It replaces the first [`HEADER`] bytes of the envelope, and the
/// rest stays as it is. Reads the header alone and returns it only after the new one gave the same data key.
pub fn rewrap(
    keys: &impl Keys,
    to: KeyName,
    place: Place<'_>,
    envelope: &[u8],
) -> Result<[u8; HEADER], Error> {
    let (header, _) = Header::read(envelope)?;
    let data_key = header.unwrap(&*find(keys, header.key)?, place)?;
    let key = find(keys, to)?;
    let new = Header::wrap(&key, place, &data_key, random()?, header.nonce)?;
    if *new.unwrap(&key, place)? != *data_key {
        return Err(Error::Encrypt);
    }
    Ok(new.bytes())
}

/// An envelope that is not wrapped with the key a rotation leads to.
pub struct Behind {
    pub area: Area,
    pub object: Vec<u8>,
    pub revision: u64,
    /// The envelope, or its header alone.
    pub envelope: Vec<u8>,
}

/// The keys of one owner that a rotation replaces, and the live envelopes they wrap. An envelope wrapped by a key of another
/// kind is not one of them: a root key sealed under its recovery key stays out of `behind` and `retire_others`. What a
/// method did is durable when it returns, and each can be repeated.
pub trait Rotating: Keys + Sync {
    type Error: From<Error> + Send;

    /// Makes `to` the current key. The older keys still open. Fails with [`Error::UnknownKey`] and changes nothing when the
    /// store does not hold `to` durably, or has taken it out of use before. Once this returns, no envelope sealed with an
    /// older key can still be stored: a writer that began before has finished or fails.
    fn write_with(&self, to: KeyName) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Some of the envelopes under any other key than `to`. Empty only when there is none.
    fn behind(&self, to: KeyName) -> impl Future<Output = Result<Vec<Behind>, Self::Error>> + Send;

    /// Puts `header` in place of the header of `was`, in one step with two checks. If the key `header` names is no longer the
    /// current one, it fails with [`Error::Overtaken`]. If the stored envelope, or its header when `was` holds that alone, has
    /// changed since `behind`, it returns and leaves it as it is.
    fn replace(
        &self,
        was: &Behind,
        header: &[u8; HEADER],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Takes the keys that `to` replaced out of use and returns true. A newer key that is not yet the current one stays. In
    /// one step with that, it checks that `to` is still the current key, or fails with [`Error::Overtaken`], and that nothing
    /// live names an older one, or returns false. Either way it then retires nothing. A backup from before the
    /// rotation still needs the older keys, so the store decides whether it keeps them elsewhere.
    fn retire_others(&self, to: KeyName) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// Moves every envelope of `owner` to the key `to`, then retires the older keys. It keeps no state of its own: after a
/// stop anywhere, the same call goes on, unless a rotation to another key finished since. An envelope that cannot be wrapped
/// anew ends it, and the older keys stay; `behind` and `rewrap` find which one. A rotation to another key that begins
/// meanwhile ends it too and does the rest. When another call retired a key this one still needed, that shows as
/// [`Error::UnknownKey`], and nothing is lost.
pub async fn rotate<R: Rotating>(store: &R, owner: &[u8], to: KeyName) -> Result<(), R::Error> {
    store.write_with(to).await?;
    loop {
        let behind = store.behind(to).await?;
        if behind.is_empty() {
            return match store.retire_others(to).await? {
                true => Ok(()),
                false => Err(Error::StillNeeded.into()),
            };
        }
        for was in &behind {
            let place = Place {
                owner,
                area: was.area,
                object: &was.object,
                revision: was.revision,
            };
            let header = rewrap(store, to, place, &was.envelope)?;
            store.replace(was, &header).await?;
        }
    }
}

struct Header {
    key: KeyName,
    nonce: [u8; NONCE],
    wrapped: [u8; WRAPPED],
}

impl Header {
    fn read(envelope: &[u8]) -> Result<(Self, &[u8]), Error> {
        match envelope {
            [VERSION, SUITE, ..] => {}
            [VERSION, _, ..] => return Err(Error::UnknownSuite),
            [_, _, ..] => return Err(Error::UnknownVersion),
            _ => return Err(Error::TooShort),
        }
        let (header, body) = envelope
            .split_first_chunk::<HEADER>()
            .ok_or(Error::TooShort)?;
        let (mut id, mut epoch) = ([0; 16], [0; 4]);
        let (mut nonce, mut wrapped) = ([0; NONCE], [0; WRAPPED]);
        id.copy_from_slice(&header[2..EPOCH_AT]);
        epoch.copy_from_slice(&header[EPOCH_AT..NONCE_AT]);
        nonce.copy_from_slice(&header[NONCE_AT..WRAPPED_AT]);
        wrapped.copy_from_slice(&header[WRAPPED_AT..]);
        let key = KeyName {
            id: Uuid::from_bytes(id),
            epoch: u32::from_be_bytes(epoch),
        };
        Ok((
            Self {
                key,
                nonce,
                wrapped,
            },
            body,
        ))
    }

    fn bytes(&self) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        bytes[0] = VERSION;
        bytes[1] = SUITE;
        bytes[2..EPOCH_AT].copy_from_slice(self.key.id.as_bytes());
        bytes[EPOCH_AT..NONCE_AT].copy_from_slice(&self.key.epoch.to_be_bytes());
        bytes[NONCE_AT..WRAPPED_AT].copy_from_slice(&self.nonce);
        bytes[WRAPPED_AT..].copy_from_slice(&self.wrapped);
        bytes
    }

    fn wrap(
        key: &WrappingKey,
        place: Place<'_>,
        data_key: &[u8; KEY],
        wrap_nonce: [u8; NONCE],
        nonce: [u8; NONCE],
    ) -> Result<Self, Error> {
        let aad = bound(Domain::EnvelopeKey, Some(key.name), place);
        let sealed = encrypt(&key.cipher, wrap_nonce, data_key, &aad)?;
        let mut wrapped = [0; WRAPPED];
        wrapped[..NONCE].copy_from_slice(&wrap_nonce);
        wrapped[NONCE..].copy_from_slice(&sealed);
        Ok(Self {
            key: key.name,
            nonce,
            wrapped,
        })
    }

    fn unwrap(&self, key: &WrappingKey, place: Place<'_>) -> Result<Zeroizing<[u8; KEY]>, Error> {
        let mut nonce = [0; NONCE];
        nonce.copy_from_slice(&self.wrapped[..NONCE]);
        let aad = bound(Domain::EnvelopeKey, Some(self.key), place);
        let opened = decrypt(&key.cipher, nonce, &self.wrapped[NONCE..], &aad)?;
        let mut data_key = Zeroizing::new([0; KEY]);
        data_key.copy_from_slice(&opened);
        Ok(data_key)
    }
}

fn seal_with(
    key: &WrappingKey,
    place: Place<'_>,
    body: &[u8],
    data_key: &[u8; KEY],
    wrap_nonce: [u8; NONCE],
    nonce: [u8; NONCE],
) -> Result<Vec<u8>, Error> {
    let header = Header::wrap(key, place, data_key, wrap_nonce, nonce)?;
    let aad = bound(Domain::EnvelopeBody, None, place);
    let sealed = encrypt(&Aes256Gcm::new(data_key.into()), nonce, body, &aad)?;
    Ok([header.bytes().as_slice(), &sealed].concat())
}

/// The AAD. Owner and object have their length before them, so no two places give the same bytes. The
/// body leaves the key out, because a rotation changes it; the wrapped data key holds it.
fn bound(domain: Domain, key: Option<KeyName>, place: Place<'_>) -> Vec<u8> {
    let mut aad = [domain.as_bytes(), &[0, VERSION, SUITE]].concat();
    if let Some(key) = key {
        aad.extend(key.id.as_bytes());
        aad.extend(key.epoch.to_be_bytes());
    }
    aad.push(place.area as u8);
    for id in [place.owner, place.object] {
        aad.extend((id.len() as u64).to_be_bytes());
        aad.extend(id);
    }
    aad.extend(place.revision.to_be_bytes());
    aad
}

fn encrypt(
    cipher: &Aes256Gcm,
    nonce: [u8; NONCE],
    msg: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, Error> {
    cipher
        .encrypt(&Nonce::<Aes256Gcm>::from(nonce), Payload { msg, aad })
        .map_err(|_| Error::Encrypt)
}

fn decrypt(
    cipher: &Aes256Gcm,
    nonce: [u8; NONCE],
    msg: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    cipher
        .decrypt(&Nonce::<Aes256Gcm>::from(nonce), Payload { msg, aad })
        .map(Zeroizing::new)
        .map_err(|_| Error::Refused)
}

fn random() -> Result<[u8; NONCE], Error> {
    let mut bytes = [0; NONCE];
    getrandom::fill(&mut bytes).map_err(|_| Error::Encrypt)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;

    const OWNER: &[u8] = b"owner-1";
    const BODY: &[u8] = b"an invented value";
    /// Written by another AES-GCM implementation (Python's cryptography) from the description in docs/core/crypto.md.
    const KNOWN: &str = "\
        0101a0a1a2a3a4a5a6a7a8a9aaabacadaeaf00000007222222222222222222222222111111111111\
        111111111111a041b69c9c25098940560f296d083e95d32eb2962104a65e15e2a13d145efd6d652a\
        083f387fccf0d1a3c943c5aa0cccfd2b9c0a0fe14948b6e5a879b6178ac2015ce16b119875b3de6e\
        48b20f0943d213";

    fn name(epoch: u32) -> KeyName {
        KeyName {
            id: Uuid::from_bytes(std::array::from_fn(|at| 0xa0 + at as u8)),
            epoch,
        }
    }

    fn key(name: KeyName, secret: u8) -> Arc<WrappingKey> {
        Arc::new(WrappingKey::new(
            name,
            &std::array::from_fn(|at| secret + at as u8),
        ))
    }

    fn place(object: &[u8]) -> Place<'_> {
        Place {
            owner: OWNER,
            area: Area::VaultItem,
            object,
            revision: 3,
        }
    }

    /// The first key is the current one. None is a missing key store.
    struct Ring(Option<Vec<Arc<WrappingKey>>>);

    impl Keys for Ring {
        fn current(&self) -> Result<Arc<WrappingKey>, Error> {
            let keys = self.0.as_ref().ok_or(Error::KeyStoreMissing)?;
            keys.first().cloned().ok_or(Error::UnknownKey)
        }

        fn named(&self, name: KeyName) -> Result<Arc<WrappingKey>, Error> {
            let keys = self.0.as_ref().ok_or(Error::KeyStoreMissing)?;
            let found = keys.iter().find(|key| key.name == name);
            found.cloned().ok_or(Error::UnknownKey)
        }
    }

    fn ring(epochs: &[u32]) -> Ring {
        Ring(Some(
            epochs.iter().map(|e| key(name(*e), *e as u8)).collect(),
        ))
    }

    #[test]
    fn version_1_keeps_its_bytes() {
        let keys = Ring(Some(vec![key(name(7), 0)]));
        let known = base16ct::lower::decode_vec(KNOWN).unwrap();
        let at = place(b"object-1");
        let data_key = std::array::from_fn(|at| 32 + at as u8);
        let sealed = seal_with(
            &keys.current().unwrap(),
            at,
            BODY,
            &data_key,
            [0x11; 12],
            [0x22; 12],
        );
        assert_eq!(sealed.unwrap(), known);
        assert_eq!(open(&keys, at, &known).unwrap().as_bytes(), BODY);
        assert_eq!(unauthenticated_key_name(&known), Ok(name(7)));
    }

    #[test]
    fn an_envelope_opens_in_its_own_place_alone() {
        let keys = ring(&[1]);
        let own = place(b"object-1");
        let sealed = seal(&keys, own, BODY).unwrap();
        assert_eq!(open(&keys, own, &sealed).unwrap().as_bytes(), BODY);
        let others = [
            Place {
                owner: b"owner-2",
                ..own
            },
            Place {
                area: Area::OauthGrant,
                ..own
            },
            Place {
                object: b"object-2",
                ..own
            },
            Place { revision: 2, ..own },
            Place {
                owner: b"owner-1o",
                object: b"bject-1",
                ..own
            },
        ];
        for other in others {
            assert_eq!(open(&keys, other, &sealed).err(), Some(Error::Refused));
            let moved = rewrap(&keys, name(1), other, &sealed);
            assert_eq!(moved, Err(Error::Refused));
        }
    }

    #[test]
    fn a_changed_or_cut_envelope_is_refused() {
        let keys = ring(&[1]);
        let at = place(b"object-1");
        let sealed = seal(&keys, at, BODY).unwrap();
        for byte in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[byte] ^= 1;
            let expected = match byte {
                0 => Error::UnknownVersion,
                1 => Error::UnknownSuite,
                2..NONCE_AT => Error::UnknownKey,
                _ => Error::Refused,
            };
            assert_eq!(open(&keys, at, &changed).err(), Some(expected), "{byte}");
            assert!(open(&keys, at, &sealed[..byte]).is_err(), "{byte}");
        }
    }

    /// The same secret under another id or epoch: only the AAD of the wrapping tells them apart.
    #[test]
    fn the_wrapping_holds_the_name_of_its_key() {
        let at = place(b"object-1");
        let sealed = seal(&Ring(Some(vec![key(name(1), 1)])), at, BODY).unwrap();
        for (byte, other) in [
            (NONCE_AT - 1, name(0)),
            (
                2,
                KeyName {
                    id: Uuid::from_u128(name(1).id.as_u128() ^ (1 << 120)),
                    epoch: 1,
                },
            ),
        ] {
            let mut changed = sealed.clone();
            changed[byte] ^= 1;
            assert_eq!(unauthenticated_key_name(&changed), Ok(other));
            let keys = Ring(Some(vec![key(other, 1)]));
            assert_eq!(open(&keys, at, &changed).err(), Some(Error::Refused));
        }
    }

    #[test]
    fn only_version_1_and_suite_1_are_read_and_the_areas_keep_their_numbers() {
        let keys = ring(&[1]);
        let at = place(b"object-1");
        let sealed = seal(&keys, at, BODY).unwrap();
        for (byte, expected) in [(0, Error::UnknownVersion), (1, Error::UnknownSuite)] {
            for value in [0, 2, 0x7b, 0xff] {
                let mut changed = sealed.clone();
                changed[byte] = value;
                assert_eq!(open(&keys, at, &changed).err(), Some(expected));
                assert_eq!(rewrap(&keys, name(1), at, &changed), Err(expected));
            }
        }
        let areas = [
            Area::VaultItem,
            Area::OauthGrant,
            Area::NodeState,
            Area::EndReport,
            Area::VaultRootKey,
        ];
        assert_eq!(areas.map(|area| area as u8), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_body_and_a_wrapped_key_are_not_taken_for_each_other() {
        let at = place(b"object-1");
        let wrapping = key(name(1), 1);
        let aad = bound(Domain::EnvelopeBody, Some(name(1)), at);
        let sealed = encrypt(&wrapping.cipher, [1; NONCE], &[2; KEY], &aad).unwrap();
        let mut wrapped = [1; WRAPPED];
        wrapped[NONCE..].copy_from_slice(&sealed);
        let header = Header {
            key: name(1),
            nonce: [3; NONCE],
            wrapped,
        };
        assert_eq!(header.unwrap(&wrapping, at).err(), Some(Error::Refused));
    }

    #[test]
    fn a_missing_key_store_and_a_missing_key_are_told_apart() {
        let at = place(b"object-1");
        let sealed = seal(&ring(&[1]), at, BODY).unwrap();
        for (keys, expected) in [
            (Ring(None), Error::KeyStoreMissing),
            (Ring(Some(vec![])), Error::UnknownKey),
        ] {
            assert_eq!(seal(&keys, at, BODY).err(), Some(expected));
            assert_eq!(open(&keys, at, &sealed).err(), Some(expected));
            assert_eq!(rewrap(&keys, name(1), at, &sealed), Err(expected));
        }
        let moved = rewrap(&ring(&[1]), name(2), at, &sealed);
        assert_eq!(moved, Err(Error::UnknownKey));
    }

    /// A store that answers with another key than the one asked for.
    struct Wrong;

    impl Keys for Wrong {
        fn current(&self) -> Result<Arc<WrappingKey>, Error> {
            Ok(key(name(1), 1))
        }

        fn named(&self, _: KeyName) -> Result<Arc<WrappingKey>, Error> {
            Ok(key(name(2), 1))
        }
    }

    #[test]
    fn a_key_of_another_epoch_is_not_used() {
        let at = place(b"object-1");
        let sealed = seal(&Wrong, at, BODY).unwrap();
        assert_eq!(open(&Wrong, at, &sealed).err(), Some(Error::UnknownKey));
    }

    #[test]
    fn every_seal_has_its_own_key_and_a_new_wrapping_leaves_the_body_alone() {
        let keys = ring(&[1, 2]);
        let at = place(b"object-1");
        let sealed = seal(&keys, at, BODY).unwrap();
        let again = seal(&keys, at, BODY).unwrap();
        let data_key = |envelope: &[u8]| {
            let (header, _) = Header::read(envelope).unwrap();
            header.unwrap(&key(name(1), 1), at).unwrap()
        };
        assert_ne!(*data_key(&sealed), *data_key(&again));
        assert_ne!(sealed[NONCE_AT..WRAPPED_AT], again[NONCE_AT..WRAPPED_AT]);
        let wrap_nonce = |header: &[u8]| header[WRAPPED_AT..WRAPPED_AT + NONCE].to_vec();
        assert_ne!(wrap_nonce(&sealed), wrap_nonce(&again));

        let header = rewrap(&keys, name(2), at, &sealed[..HEADER]).unwrap();
        assert_eq!(header[NONCE_AT..WRAPPED_AT], sealed[NONCE_AT..WRAPPED_AT]);
        let twice = rewrap(&keys, name(2), at, &sealed).unwrap();
        assert_ne!(wrap_nonce(&header), wrap_nonce(&twice));
        let moved = [&header, &sealed[HEADER..]].concat();
        assert_eq!(open(&ring(&[2]), at, &moved).unwrap().as_bytes(), BODY);
        assert_eq!(open(&ring(&[1]), at, &moved).err(), Some(Error::UnknownKey));
    }

    #[derive(Debug, PartialEq)]
    enum Ended {
        Stopped,
        Envelope(Error),
    }

    impl From<Error> for Ended {
        fn from(error: Error) -> Self {
            Self::Envelope(error)
        }
    }

    /// The place of a row, in another area than the one of the other tests.
    fn row(object: &[u8]) -> Place<'_> {
        Place {
            area: Area::NodeState,
            ..place(object)
        }
    }

    struct Disk {
        /// The first is the current one.
        keys: Vec<u32>,
        retired: Vec<u32>,
        rows: BTreeMap<Vec<u8>, Vec<u8>>,
    }

    impl Disk {
        fn write_with(&mut self, epoch: u32) -> Result<(), Error> {
            if self.retired.contains(&epoch) {
                return Err(Error::UnknownKey);
            }
            self.keys.retain(|key| *key != epoch);
            self.keys.insert(0, epoch);
            Ok(())
        }

        fn retire_others(&mut self, epoch: u32) -> Result<bool, Error> {
            if self.keys[0] != epoch {
                return Err(Error::Overtaken);
            }
            let done = |envelope: &Vec<u8>| unauthenticated_key_name(envelope) == Ok(name(epoch));
            let safe = self.rows.values().all(done);
            if safe {
                self.retired.extend(self.keys.drain(1..));
            }
            Ok(safe)
        }

        fn move_all(&mut self, epoch: u32) {
            for (object, envelope) in &mut self.rows {
                let header = rewrap(&ring(&self.keys), name(epoch), row(object), envelope);
                envelope[..HEADER].copy_from_slice(&header.unwrap());
            }
        }
    }

    /// Keeps what was written across a stop, which comes before or after the write of one step.
    struct Vault {
        disk: Mutex<Disk>,
        stop: Mutex<Option<(usize, bool)>>,
        steps: Mutex<usize>,
        /// The steps before which another rotation, to key 3, moves everything and retires the rest.
        other: Option<(usize, usize)>,
        /// The step before which an envelope under key 1 appears.
        late: Option<usize>,
    }

    impl Vault {
        fn new() -> Self {
            let rows = [b"a", b"b", b"c"].map(|object| {
                let sealed = seal(&ring(&[1]), row(object), BODY).unwrap();
                (object.to_vec(), sealed)
            });
            Self {
                disk: Mutex::new(Disk {
                    keys: vec![1],
                    retired: Vec::new(),
                    rows: rows.into(),
                }),
                stop: Mutex::new(None),
                steps: Mutex::new(0),
                other: None,
                late: None,
            }
        }

        fn step<T>(&self, write: impl FnOnce(&mut Disk) -> T) -> Result<T, Ended> {
            let at = {
                let mut steps = self.steps.lock().unwrap();
                *steps += 1;
                *steps - 1
            };
            if self.late == Some(at) {
                let sealed = seal(&ring(&[1]), row(b"d"), BODY).unwrap();
                self.disk.lock().unwrap().rows.insert(b"d".to_vec(), sealed);
            }
            if let Some((moves, retires)) = self.other {
                let mut disk = self.disk.lock().unwrap();
                if at == moves {
                    disk.write_with(3).unwrap();
                    disk.move_all(3);
                }
                if at == retires {
                    // Refused when the first one came after it.
                    let _ = disk.retire_others(3);
                }
            }
            let mut stop = self.stop.lock().unwrap();
            let now = match stop.as_mut() {
                Some((0, after)) => Some(*after),
                Some((left, _)) => {
                    *left -= 1;
                    None
                }
                None => None,
            };
            if now == Some(false) {
                return Err(Ended::Stopped);
            }
            let done = write(&mut self.disk.lock().unwrap());
            if now == Some(true) {
                Err(Ended::Stopped)
            } else {
                Ok(done)
            }
        }

        fn assert_readable(&self) {
            // Copied first: opening takes the lock again.
            let rows = self.disk.lock().unwrap().rows.clone();
            for (object, envelope) in &rows {
                let opened = open(self, row(object), envelope).unwrap();
                assert_eq!(opened.as_bytes(), BODY);
            }
        }

        fn assert_only(&self, epoch: u32) {
            self.assert_readable();
            let disk = self.disk.lock().unwrap();
            assert_eq!(disk.keys, [epoch]);
            for envelope in disk.rows.values() {
                assert_eq!(unauthenticated_key_name(envelope), Ok(name(epoch)));
            }
        }
    }

    impl Keys for Vault {
        fn current(&self) -> Result<Arc<WrappingKey>, Error> {
            let keys = self.disk.lock().unwrap().keys.clone();
            ring(&keys).current()
        }

        fn named(&self, name: KeyName) -> Result<Arc<WrappingKey>, Error> {
            let keys = self.disk.lock().unwrap().keys.clone();
            ring(&keys).named(name)
        }
    }

    impl Rotating for Vault {
        type Error = Ended;

        async fn write_with(&self, to: KeyName) -> Result<(), Ended> {
            Ok(self.step(|disk| disk.write_with(to.epoch))??)
        }

        async fn behind(&self, to: KeyName) -> Result<Vec<Behind>, Ended> {
            self.step(|disk| {
                let behind = disk
                    .rows
                    .iter()
                    .filter(|(_, envelope)| unauthenticated_key_name(envelope) != Ok(to));
                let behind = behind.take(2).map(|(object, envelope)| Behind {
                    area: Area::NodeState,
                    object: object.clone(),
                    revision: 3,
                    envelope: envelope.clone(),
                });
                behind.collect()
            })
        }

        async fn replace(&self, was: &Behind, header: &[u8; HEADER]) -> Result<(), Ended> {
            self.step(|disk| {
                if unauthenticated_key_name(header) != Ok(name(disk.keys[0])) {
                    return Err(Error::Overtaken);
                }
                let row = disk.rows.get_mut(&was.object).unwrap();
                if *row == was.envelope {
                    row[..HEADER].copy_from_slice(header);
                }
                Ok(())
            })??;
            Ok(())
        }

        async fn retire_others(&self, to: KeyName) -> Result<bool, Ended> {
            Ok(self.step(|disk| disk.retire_others(to.epoch))??)
        }
    }

    #[tokio::test]
    async fn a_rotation_stopped_before_or_after_any_step_goes_on_and_loses_nothing() {
        let mut stops = 0;
        for after in [false, true] {
            for at in 0.. {
                let vault = Vault::new();
                *vault.stop.lock().unwrap() = Some((at, after));
                let ended = rotate(&vault, OWNER, name(2)).await;
                vault.assert_readable();
                if ended.is_ok() {
                    vault.assert_only(2);
                    break;
                }
                assert_eq!(ended, Err(Ended::Stopped));
                stops += 1;
                *vault.stop.lock().unwrap() = None;
                // The next one may also lead to a newer key than the one that stopped.
                let to = 2 + at as u32 % 2;
                rotate(&vault, OWNER, name(to)).await.unwrap();
                vault.assert_only(to);
            }
        }
        // write_with, three searches, three replacements and retire_others, each stopped before and after.
        assert_eq!(stops, 16);
    }

    /// The other one starts before each step of the first, and retires at once, one step later, or not before the first ends.
    #[tokio::test]
    async fn a_rotation_overtaken_by_another_fails_and_loses_nothing() {
        const RETIRES: usize = 7;
        for later in [0, 1, 100] {
            for moves in 0..=RETIRES {
                let mut vault = Vault::new();
                vault.other = Some((moves, moves + later));
                let ended = rotate(&vault, OWNER, name(2)).await;
                vault.assert_readable();
                if moves == 0 {
                    // The other one was there first, so this one overtakes it.
                    assert_eq!(ended, Ok(()));
                    vault.assert_only(2);
                    continue;
                }
                assert!(ended.is_err(), "{moves} {later}");
                if moves == RETIRES {
                    assert_eq!(ended, Err(Ended::Envelope(Error::Overtaken)));
                }
                assert_eq!(vault.disk.lock().unwrap().keys[0], 3);
                vault.other = None;
                rotate(&vault, OWNER, name(3)).await.unwrap();
                vault.assert_only(3);
            }
        }
    }

    #[tokio::test]
    async fn a_stopped_rotation_does_not_bring_back_a_key_that_a_newer_one_retired() {
        let vault = Vault::new();
        *vault.stop.lock().unwrap() = Some((0, true));
        let ended = rotate(&vault, OWNER, name(2)).await;
        assert_eq!(ended, Err(Ended::Stopped));
        *vault.stop.lock().unwrap() = None;
        rotate(&vault, OWNER, name(3)).await.unwrap();
        let ended = rotate(&vault, OWNER, name(2)).await;
        assert_eq!(ended, Err(Ended::Envelope(Error::UnknownKey)));
        vault.assert_only(3);
    }

    #[tokio::test]
    async fn an_envelope_that_appears_after_the_last_search_keeps_the_older_key() {
        let mut vault = Vault::new();
        vault.late = Some(7);
        let ended = rotate(&vault, OWNER, name(2)).await;
        assert_eq!(ended, Err(Ended::Envelope(Error::StillNeeded)));
        assert_eq!(vault.disk.lock().unwrap().keys, [2, 1]);
        vault.assert_readable();
        rotate(&vault, OWNER, name(2)).await.unwrap();
        vault.assert_only(2);
    }

    #[tokio::test]
    async fn an_envelope_that_cannot_be_wrapped_anew_keeps_the_older_key() {
        let vault = Vault::new();
        let row = b"b".to_vec();
        vault.disk.lock().unwrap().rows.get_mut(&row).unwrap()[HEADER - 1] ^= 1;
        let ended = rotate(&vault, OWNER, name(2)).await;
        assert_eq!(ended, Err(Ended::Envelope(Error::Refused)));
        assert_eq!(vault.disk.lock().unwrap().keys, [2, 1]);
    }
}
