use super::*;

pub const LIMIT: usize = 32 << 20;

#[derive(Serialize, Deserialize)]
struct Manifest {
    handle: Handle,
    snapshot: Snapshot,
    after: Vec<State>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid kept copy")
}

impl Manifest {
    fn objects(&self, id: Uuid) -> io::Result<BTreeMap<&str, usize>> {
        let roots = &self.handle.roots;
        let prints = self.handle.after.as_ref().ok_or_else(invalid)?;
        if id != self.handle.id
            || id != self.snapshot.id
            || roots.is_empty()
            || [self.snapshot.scopes.len(), self.after.len(), prints.len()]
                .iter()
                .any(|n| *n != roots.len())
        {
            return Err(invalid());
        }
        let mut sizes = BTreeMap::new();
        for (i, scope) in self.snapshot.scopes.iter().enumerate() {
            let digest = base16ct::lower::encode_string(&Sha256::digest(serde_json::to_vec(
                &self.after[i],
            )?));
            if roots[i].path != scope.root
                || roots[i].git != scope.git
                || prints[i].as_ref() != Some(&digest)
            {
                return Err(invalid());
            }
            for f in scope.files.iter().chain(&scope.git_dir) {
                if f.kind != Kind::File || f.tracked {
                    continue;
                }
                let hash = f.hash.as_deref().ok_or_else(invalid)?;
                let size = usize::try_from(f.size).map_err(|_| invalid())?;
                if hash.len() != 64
                    || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                    || sizes.insert(hash, size).is_some_and(|old| old != size)
                {
                    return Err(invalid());
                }
            }
        }
        Ok(sizes)
    }
}

pub fn pack(kept: &Path, handle: &Handle) -> io::Result<Vec<u8>> {
    let _lock = hold(kept, false)?;
    let manifest = Manifest {
        handle: handle.clone(),
        snapshot: read_snapshot(kept, handle.id).ok_or_else(invalid)?,
        after: serde_json::from_slice(&fs::read(after_path(kept, handle.id))?)?,
    };
    let mut bytes = serde_json::to_vec(&manifest)?;
    bytes.push(b'\n');
    for (hash, size) in manifest.objects(handle.id)? {
        if size > LIMIT.saturating_sub(bytes.len()) {
            return Err(invalid());
        }
        let start = bytes.len();
        fs::File::open(object(kept, hash))?
            .take(size as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() - start != size
            || base16ct::lower::encode_string(&Sha256::digest(&bytes[start..])) != hash
        {
            return Err(invalid());
        }
    }
    if bytes.len() > LIMIT {
        return Err(invalid());
    }
    Ok(bytes)
}

struct Archive<'a> {
    manifest: Manifest,
    objects: Vec<(String, &'a [u8])>,
}

fn parse(id: Uuid, bytes: &[u8]) -> io::Result<Archive<'_>> {
    let mut parts = bytes.splitn(2, |b| *b == b'\n');
    let manifest: Manifest = serde_json::from_slice(parts.next().ok_or_else(invalid)?)?;
    let mut rest = parts.next().ok_or_else(invalid)?;
    let mut objects = Vec::new();
    for (hash, size) in manifest.objects(id)? {
        let data = rest.split_off(..size).ok_or_else(invalid)?;
        if base16ct::lower::encode_string(&Sha256::digest(data)) != hash {
            return Err(invalid());
        }
        objects.push((hash.to_owned(), data));
    }
    if !rest.is_empty() {
        return Err(invalid());
    }
    Ok(Archive { manifest, objects })
}

pub(crate) fn valid(id: Uuid, bytes: &[u8]) -> bool {
    parse(id, bytes).is_ok()
}

/// The digest must come from the node's original upload, independently of the returned bytes.
pub fn unpack(kept: &Path, id: Uuid, digest: &str, bytes: &[u8]) -> io::Result<Handle> {
    if base16ct::lower::encode_string(&Sha256::digest(bytes)) != digest {
        return Err(invalid());
    }
    let Archive { manifest, objects } = parse(id, bytes)?;
    let _lock = hold(kept, true)?;
    for (hash, data) in objects {
        let path = object(kept, &hash);
        fs::create_dir_all(path.parent().unwrap())?;
        save(&path, data)?;
    }
    write_json(&after_path(kept, id), &manifest.after)?;
    write_json(&stored(kept, id), &manifest.snapshot)?;
    Ok(manifest.handle)
}

pub(crate) fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(Uuid::new_v4().to_string());
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
