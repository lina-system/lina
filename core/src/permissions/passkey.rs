//! The optional passkey check on approvals (lina#84): the passkeys the owner registered, the challenges the core
//! issued, and the check of what a browser signed with one.
//!
//! Only ES256 is taken, which is what Touch ID and Face ID passkeys use, and no attestation is asked for: a passkey is
//! registered from an owner device. Each caller holds the events lock, so the option, the passkeys and the card do not
//! change between a check and what it allows.

#[cfg(any(test, feature = "test-tools"))]
pub mod stand_in;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use url::{Host, Url};
use uuid::Uuid;

use crate::permissions::ask::todo::content_version;
use crate::settings;
use crate::store::{StoreError, Transaction};

/// Flags of the authenticator data: the person was present (bit 0) and proved who they are (bit 2).
const PRESENT_AND_VERIFIED: u8 = 0b101;
/// The authenticator data holds the new credential (bit 6).
const ATTESTED: u8 = 0b100_0000;
/// An ES256 key as an authenticator writes it: a COSE map in canonical CBOR, so the bytes around the two coordinates
/// never vary.
const COSE_X: &[u8] = &[0xa5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 0x20];
const COSE_Y: &[u8] = &[0x22, 0x58, 0x20];

const ISSUE: &str = "INSERT INTO permissions.passkey_challenges (challenge, purpose, todo_id, digest, device, expires_at)
    VALUES ($1, $2, $3, $4, $5, clock_timestamp() + interval '5 minutes')
    RETURNING extract(epoch FROM expires_at)::bigint";
const EXPIRED: &str =
    "DELETE FROM permissions.passkey_challenges WHERE expires_at < clock_timestamp()";
const TAKE: &str = "UPDATE permissions.passkey_challenges SET used_at = clock_timestamp()
    WHERE challenge = $1 AND purpose = $2 AND todo_id IS NOT DISTINCT FROM $3 AND digest IS NOT DISTINCT FROM $4
        AND device = $5 AND used_at IS NULL AND expires_at > clock_timestamp()";
const KEY: &str = "SELECT public_key, sign_count FROM permissions.passkeys
    WHERE credential_id = $1 AND removed_at IS NULL FOR UPDATE";
const USED: &str =
    "UPDATE permissions.passkeys SET sign_count = $2, last_used_at = clock_timestamp()
    WHERE credential_id = $1";
const ADD: &str =
    "INSERT INTO permissions.passkeys (credential_id, public_key, sign_count, name, registered_by)
    VALUES ($1, $2, $3, $4, $5) ON CONFLICT (credential_id) DO NOTHING";
const ACTIVE: &str =
    "SELECT credential_id, name, registered_by, extract(epoch FROM created_at)::bigint,
        extract(epoch FROM last_used_at)::bigint
    FROM permissions.passkeys WHERE removed_at IS NULL ORDER BY created_at, credential_id";
const REMOVE: &str = "UPDATE permissions.passkeys SET removed_at = clock_timestamp()
    WHERE credential_id = $1 AND removed_at IS NULL";

/// Where the app is served, which a passkey is bound to. It is a flag of `serve` and never read from a request.
#[derive(Clone, Debug)]
pub struct Site {
    origin: String,
    rp_id: String,
}

impl Site {
    /// An `https` origin with a host name, or `http://localhost`: elsewhere browsers offer no passkeys.
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text).ok()?;
        let Some(Host::Domain(host)) = url.host() else {
            return None;
        };
        let secure = url.scheme() == "https" || (url.scheme() == "http" && host == "localhost");
        (secure && url.origin().ascii_serialization() == text).then(|| Self {
            origin: text.to_owned(),
            rp_id: host.to_owned(),
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }
}

/// What a challenge is for. One issued for one purpose proves nothing for another.
#[derive(Clone, Copy, Debug)]
pub enum Purpose<'a> {
    /// Adding a passkey. With the option on, a registered passkey signs the same challenge.
    Register,
    Approve {
        todo: Uuid,
        digest: &'a str,
    },
    /// Turning the option on or off.
    Switch,
}

impl Purpose<'_> {
    fn parts(&self) -> (&'static str, Option<Uuid>, Option<&str>) {
        match self {
            Self::Register => ("register", None, None),
            Self::Approve { todo, digest } => ("approve", Some(*todo), Some(digest)),
            Self::Switch => ("switch", None, None),
        }
    }
}

/// What a card asks for, whole: a challenge issued for it counts for no other content of the same card.
pub fn digest(what: &str, once_key: Option<&str>, approval: Option<&Value>) -> String {
    let card = json!({"what": what, "once_key": once_key, "approval": approval});
    content_version("passkey_approval", &card)
}

/// The browser's answer to `navigator.credentials.get`, each field base64url without padding.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assertion {
    credential_id: String,
    authenticator_data: String,
    client_data: String,
    signature: String,
}

/// The browser's answer to `navigator.credentials.create`, each field base64url without padding. The credential ID and
/// the public key are read from the authenticator data.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Creation {
    authenticator_data: String,
    client_data: String,
}

/// A passkey's signature that was checked, over a challenge that is spent now.
#[derive(Clone, Debug)]
pub struct Signed {
    credential: String,
    challenge: Vec<u8>,
}

/// How the owner confirmed an answer, as its record names it.
#[derive(Clone, Debug)]
pub enum Method {
    Button,
    Passkey(Signed),
}

impl Method {
    /// Adds the check to the evidence of an `approval_answer` row.
    pub(crate) fn record(&self, mut evidence: Value) -> Value {
        match self {
            Self::Button => evidence["method"] = json!("button"),
            Self::Passkey(signed) => {
                evidence["method"] = json!("passkey");
                evidence["passkey"] = json!(signed.credential);
            }
        }
        evidence
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// This needs a passkey's signature and none was sent.
    Required,
    /// What was signed proves nothing here. It does not say why, so nobody can probe for the reason.
    Invalid,
    /// The core does not know where the app is served.
    NoOrigin,
    /// No passkey is registered to turn the option on with.
    NoPasskey,
    AlreadyRegistered,
    /// The option is on and this is the last passkey.
    Last,
}

fn decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

/// The challenge the browser was asked to sign, when its client data is of `kind` and from the app's own page.
fn asked(site: &Site, client_data: &[u8], kind: &str) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    struct ClientData {
        #[serde(rename = "type")]
        kind: String,
        challenge: String,
        origin: String,
        #[serde(default, rename = "crossOrigin")]
        cross_origin: bool,
    }
    let data: ClientData = serde_json::from_slice(client_data).ok()?;
    let ours = data.kind == kind && data.origin == site.origin && !data.cross_origin;
    ours.then(|| decode(&data.challenge)).flatten()
}

/// The flags, the signature counter and the rest of the authenticator data, when it is for this site and the person
/// was present and verified.
fn authenticated<'a>(site: &Site, data: &'a [u8]) -> Option<(u8, i64, &'a [u8])> {
    let (rp, rest) = data.split_at_checked(32)?;
    let (&flags, rest) = rest.split_first()?;
    let (count, rest) = rest.split_first_chunk::<4>()?;
    let ours = rp == &Sha256::digest(site.rp_id.as_bytes())[..]
        && flags & PRESENT_AND_VERIFIED == PRESENT_AND_VERIFIED;
    ours.then(|| (flags, i64::from(u32::from_be_bytes(*count)), rest))
}

struct Created {
    challenge: Vec<u8>,
    credential_id: Vec<u8>,
    public_key: Vec<u8>,
    count: i64,
}

fn created(site: &Site, made: &Creation) -> Option<Created> {
    let challenge = asked(site, &decode(&made.client_data)?, "webauthn.create")?;
    let data = decode(&made.authenticator_data)?;
    let (flags, count, rest) = authenticated(site, &data)?;
    if flags & ATTESTED == 0 {
        return None;
    }
    // The authenticator's model comes first, which nothing here depends on.
    let (_, rest) = rest.split_at_checked(16)?;
    let (length, rest) = rest.split_first_chunk::<2>()?;
    let (credential_id, rest) = rest.split_at_checked(usize::from(u16::from_be_bytes(*length)))?;
    let (x, rest) = rest.strip_prefix(COSE_X)?.split_at_checked(32)?;
    let (y, _) = rest.strip_prefix(COSE_Y)?.split_at_checked(32)?;
    let public_key = [&[4][..], x, y].concat();
    VerifyingKey::from_sec1_bytes(&public_key).ok()?;
    (1..=1023).contains(&credential_id.len()).then(|| Created {
        challenge,
        credential_id: credential_id.to_vec(),
        public_key,
        count,
    })
}

/// The challenge an assertion signed and the passkey's new counter, when `public_key` made the signature. A counter
/// that does not grow means a copied passkey; one that is always zero is of a synced passkey, which has none.
fn signed(
    site: &Site,
    assertion: &Assertion,
    public_key: &[u8],
    seen: i64,
) -> Option<(Vec<u8>, i64)> {
    let client_data = decode(&assertion.client_data)?;
    let data = decode(&assertion.authenticator_data)?;
    let challenge = asked(site, &client_data, "webauthn.get")?;
    let (_, count, _) = authenticated(site, &data)?;
    if (count, seen) != (0, 0) && count <= seen {
        return None;
    }
    let message = [&data[..], &Sha256::digest(&client_data)[..]].concat();
    let signature = Signature::from_der(&decode(&assertion.signature)?).ok()?;
    let key = VerifyingKey::from_sec1_bytes(public_key).ok()?;
    key.verify(&message, &signature).ok()?;
    Some((challenge, count))
}

/// Issues a challenge to `device` and returns it with the time it expires.
pub async fn issue(
    tx: &Transaction<'_>,
    purpose: Purpose<'_>,
    device: &str,
) -> Result<(String, i64), StoreError> {
    tx.execute(EXPIRED, &[]).await?;
    let mut challenge = [0u8; 32];
    getrandom::fill(&mut challenge).expect("the system random source");
    let (word, todo, digest) = purpose.parts();
    let row = tx
        .query_one(
            ISSUE,
            &[&challenge.as_slice(), &word, &todo, &digest, &device],
        )
        .await?;
    Ok((URL_SAFE_NO_PAD.encode(challenge), row.get(0)))
}

/// Spends the challenge: at most one caller gets `true` for it.
async fn take(
    tx: &Transaction<'_>,
    challenge: &[u8],
    purpose: Purpose<'_>,
    device: &str,
) -> Result<bool, StoreError> {
    let (word, todo, digest) = purpose.parts();
    let taken = tx
        .execute(TAKE, &[&challenge, &word, &todo, &digest, &device])
        .await?;
    Ok(taken == 1)
}

async fn confirmed(
    tx: &Transaction<'_>,
    site: &Site,
    purpose: Purpose<'_>,
    device: &str,
    assertion: &Assertion,
) -> Result<Option<Signed>, StoreError> {
    let Some(id) = decode(&assertion.credential_id) else {
        return Ok(None);
    };
    let Some(row) = tx.query_opt(KEY, &[&id]).await? else {
        return Ok(None);
    };
    let (key, seen): (Vec<u8>, i64) = (row.get(0), row.get(1));
    let Some((challenge, count)) = signed(site, assertion, &key, seen) else {
        return Ok(None);
    };
    if !take(tx, &challenge, purpose, device).await? {
        return Ok(None);
    }
    tx.execute(USED, &[&id, &count]).await?;
    Ok(Some(Signed {
        credential: URL_SAFE_NO_PAD.encode(&id),
        challenge,
    }))
}

/// A registered passkey's signature for `purpose` from `device`, whether the option is on or off.
async fn required(
    tx: &Transaction<'_>,
    site: Option<&Site>,
    purpose: Purpose<'_>,
    device: Option<&str>,
    assertion: Option<&Assertion>,
) -> Result<Result<Signed, Refused>, StoreError> {
    let Some(site) = site else {
        return Ok(Err(Refused::NoOrigin));
    };
    let (Some(device), Some(assertion)) = (device, assertion) else {
        return Ok(Err(Refused::Required));
    };
    Ok(confirmed(tx, site, purpose, device, assertion)
        .await?
        .ok_or(Refused::Invalid))
}

/// The one rule of the option: while it is on, `purpose` needs a registered passkey's signature from `device`.
pub async fn check(
    tx: &Transaction<'_>,
    site: Option<&Site>,
    purpose: Purpose<'_>,
    device: Option<&str>,
    assertion: Option<&Assertion>,
) -> Result<Result<Method, Refused>, StoreError> {
    if !settings::passkey_approvals(tx).await? {
        return Ok(Ok(Method::Button));
    }
    let signed = required(tx, site, purpose, device, assertion).await?;
    Ok(signed.map(Method::Passkey))
}

/// Adds a passkey and returns its credential ID. While the option is on a registered passkey must sign the same
/// challenge, or one device alone could add the passkey it then approves with.
pub async fn register(
    tx: &Transaction<'_>,
    site: Option<&Site>,
    name: &str,
    made: &Creation,
    device: (&str, &Value),
    assertion: Option<&Assertion>,
) -> Result<Result<String, Refused>, StoreError> {
    let (device, by) = device;
    let Some(site) = site else {
        return Ok(Err(Refused::NoOrigin));
    };
    let Some(new) = created(site, made) else {
        return Ok(Err(Refused::Invalid));
    };
    let ours = match check(tx, Some(site), Purpose::Register, Some(device), assertion).await? {
        Ok(Method::Button) => take(tx, &new.challenge, Purpose::Register, device).await?,
        Ok(Method::Passkey(signed)) => signed.challenge == new.challenge,
        Err(refused) => return Ok(Err(refused)),
    };
    if !ours {
        return Ok(Err(Refused::Invalid));
    }
    let added = tx
        .execute(
            ADD,
            &[&new.credential_id, &new.public_key, &new.count, &name, &by],
        )
        .await?;
    Ok(if added == 1 {
        Ok(URL_SAFE_NO_PAD.encode(&new.credential_id))
    } else {
        Err(Refused::AlreadyRegistered)
    })
}

/// The registered passkeys, oldest first.
pub async fn active(tx: &Transaction<'_>) -> Result<Vec<Value>, StoreError> {
    Ok(tx
        .query(ACTIVE, &[])
        .await?
        .iter()
        .map(|row| {
            json!({
                "id": URL_SAFE_NO_PAD.encode(row.get::<_, &[u8]>(0)),
                "name": row.get::<_, &str>(1),
                "registered_by": row.get::<_, Value>(2),
                "created_at": row.get::<_, i64>(3),
                "last_used_at": row.get::<_, Option<i64>>(4),
            })
        })
        .collect())
}

/// Removes a passkey; `false` when none has this ID. The last one stays while the option is on, since no approval could
/// be given without it.
pub async fn remove(
    tx: &Transaction<'_>,
    credential: &str,
) -> Result<Result<bool, Refused>, StoreError> {
    let Some(id) = decode(credential) else {
        return Ok(Ok(false));
    };
    let left = active(tx).await?;
    if matches!(&left[..], [last] if last["id"] == credential)
        && settings::passkey_approvals(tx).await?
    {
        return Ok(Err(Refused::Last));
    }
    Ok(Ok(tx.execute(REMOVE, &[&id]).await? == 1))
}

/// Whether approvals need a passkey and none is left, so none can be given. [`remove`] never leaves it so, but a restore
/// can: it removes a passkey again that the person had replaced by one the backup does not have.
pub(crate) async fn none_left(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    Ok(settings::passkey_approvals(tx).await? && active(tx).await?.is_empty())
}

/// Whether the option may be turned `on` or off. Turning it on always needs a registered passkey that signs, so it
/// never locks approvals behind passkeys that are lost or belong to another host name.
pub async fn may_switch(
    tx: &Transaction<'_>,
    site: Option<&Site>,
    on: bool,
    device: &str,
    assertion: Option<&Assertion>,
) -> Result<Result<(), Refused>, StoreError> {
    if !on {
        let off = check(tx, site, Purpose::Switch, Some(device), assertion).await?;
        return Ok(off.map(drop));
    }
    if site.is_some() && active(tx).await?.is_empty() {
        return Ok(Err(Refused::NoPasskey));
    }
    let signed = required(tx, site, Purpose::Switch, Some(device), assertion).await?;
    Ok(signed.map(drop))
}

#[cfg(test)]
mod tests {
    use super::stand_in::StandIn;
    use super::*;

    const ORIGIN: &str = "https://lina.example.com";

    fn site() -> Site {
        Site::parse(ORIGIN).unwrap()
    }

    fn asserted(passkey: &StandIn, challenge: &str) -> Assertion {
        serde_json::from_value(passkey.sign(challenge)).unwrap()
    }

    fn made(passkey: &StandIn, challenge: &str) -> Creation {
        serde_json::from_value(passkey.create(challenge)).unwrap()
    }

    #[test]
    fn a_site_is_an_origin_that_browsers_offer_passkeys_on() {
        for (text, rp_id) in [
            ("https://lina.example.com", Some("lina.example.com")),
            ("https://lina.example.com:8443", Some("lina.example.com")),
            ("http://localhost:3000", Some("localhost")),
            ("http://lina.example.com", None),
            ("https://lina.example.com/", None),
            ("https://lina.example.com/app", None),
            ("https://192.0.2.1", None),
            ("lina.example.com", None),
        ] {
            let site = Site::parse(text);
            assert_eq!(site.as_ref().map(Site::rp_id), rp_id, "{text}");
        }
    }

    #[test]
    fn only_the_registered_key_s_verified_signature_on_this_site_counts() {
        let challenge = URL_SAFE_NO_PAD.encode([7; 32]);
        let passkey = StandIn::new(ORIGIN);
        let key = created(&site(), &made(&passkey, &challenge)).unwrap();
        assert_eq!(key.credential_id, passkey.id);
        assert_eq!(key.challenge, [7; 32]);
        let check = |assertion: &Assertion, seen| signed(&site(), assertion, &key.public_key, seen);
        assert_eq!(
            check(&asserted(&passkey, &challenge), 0),
            Some((vec![7; 32], 0)),
            "a synced passkey always counts zero"
        );

        type Change = fn(&mut StandIn);
        let wrong: [(&str, Change); 6] = [
            ("origin", |p| p.origin = "https://other.example.com".into()),
            ("cross origin", |p| p.cross_origin = true),
            ("relying party", |p| p.rp_id = "other.example.com".into()),
            ("kind", |p| p.get = "webauthn.create"),
            ("not verified", |p| p.flags = 0b001),
            ("not present", |p| p.flags = 0b100),
        ];
        for (case, change) in wrong {
            let mut passkey = passkey.clone();
            change(&mut passkey);
            assert_eq!(check(&asserted(&passkey, &challenge), 0), None, "{case}");
        }

        let mut other = StandIn::new(ORIGIN);
        other.id.clone_from(&passkey.id);
        assert_eq!(check(&asserted(&other, &challenge), 0), None, "key");
        let mut changed = asserted(&passkey, &challenge);
        changed.client_data = asserted(&passkey, &URL_SAFE_NO_PAD.encode([8; 32])).client_data;
        assert_eq!(check(&changed, 0), None, "challenge changed after signing");
        for broken in ["", "AAAA", "not base64url!"] {
            let mut changed = asserted(&passkey, &challenge);
            changed.signature = broken.to_owned();
            assert_eq!(check(&changed, 0), None, "signature {broken:?}");
        }

        let mut counting = passkey.clone();
        counting.count = 5;
        for (seen, grown) in [(0, true), (4, true), (5, false), (6, false)] {
            let counted = check(&asserted(&counting, &challenge), seen);
            assert_eq!(counted.is_some(), grown, "5 after {seen}");
        }
        assert_eq!(check(&asserted(&passkey, &challenge), 5), None, "0 after 5");
    }

    #[test]
    fn a_registration_needs_this_site_a_verified_person_and_an_es256_key() {
        let challenge = URL_SAFE_NO_PAD.encode([7; 32]);
        let passkey = StandIn::new(ORIGIN);
        type Change = fn(&mut StandIn);
        let wrong: [(&str, Change); 5] = [
            ("origin", |p| p.origin = "https://other.example.com".into()),
            ("relying party", |p| p.rp_id = "other.example.com".into()),
            ("kind", |p| p.create = "webauthn.get"),
            ("not verified", |p| p.flags = 0b001),
            ("no credential ID", |p| p.id.clear()),
        ];
        for (case, change) in wrong {
            let mut passkey = passkey.clone();
            change(&mut passkey);
            let made = made(&passkey, &challenge);
            assert!(created(&site(), &made).is_none(), "{case}");
        }
        let good = made(&passkey, &challenge);
        let data = decode(&good.authenticator_data).unwrap();
        // The byte that names ES256 in the key, after the fixed part and the credential ID.
        let algorithm = 32 + 1 + 4 + 16 + 2 + passkey.id.len() + 4;
        for (case, data) in [
            ("algorithm", {
                let mut data = data.clone();
                assert_eq!(data[algorithm], 0x26);
                data[algorithm] = 0x27;
                data
            }),
            ("cut short", data[..data.len() - 1].to_vec()),
            ("no key", data[..37].to_vec()),
        ] {
            let made = Creation {
                authenticator_data: URL_SAFE_NO_PAD.encode(data),
                ..good.clone()
            };
            assert!(created(&site(), &made).is_none(), "{case}");
        }
    }

    #[test]
    fn a_digest_names_the_whole_card() {
        let approval = json!({"target": "Send the report", "revision": "r1"});
        let first = digest("Send it?", Some("outward:1"), Some(&approval));
        let changed = json!({"target": "Send the report twice", "revision": "r1"});
        for other in [
            digest("Send all?", Some("outward:1"), Some(&approval)),
            digest("Send it?", Some("outward:2"), Some(&approval)),
            digest("Send it?", Some("outward:1"), Some(&changed)),
        ] {
            assert_ne!(first, other);
        }
    }
}
