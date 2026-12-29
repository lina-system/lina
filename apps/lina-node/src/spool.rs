// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One durable record for the node's one slot. A restart must finish delivery
//! (including a revoked worker's exit receipt) before accepting another claim.

use crate::{
    digest::{hex, sha256},
    json::invalid,
};
use lina_contract::{NodeId, RunId, node::Claim};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Seek, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub fn uuid(text: &str) -> io::Result<[u8; 16]> {
    if text.len() != 36
        || !text.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(invalid());
    }
    Ok(u128::from_str_radix(&text.replace('-', ""), 16)
        .map_err(|_| invalid())?
        .to_be_bytes())
}

#[derive(Clone)]
pub struct Held {
    pub claim: Claim,
    pub key: String,
}

impl Held {
    pub fn new(node: &NodeId, run: &str, key: &str) -> io::Result<Self> {
        uuid(run)?;
        let claim = Claim {
            node: node.clone(),
            run: RunId::new(run).map_err(|_| invalid())?,
            claim_hash: sha256(&uuid(key)?),
        };
        Ok(Self {
            claim,
            key: key.to_owned(),
        })
    }
}

pub enum Record {
    End(Held, String, bool),
    Result(Held, String),
    Exit(Claim),
}

pub struct Spool {
    dir: PathBuf,
    lock: File,
    output: File,
    node: NodeId,
    binding: String,
}

impl Spool {
    pub fn open(path: &Path, node: NodeId, binding: String) -> io::Result<Self> {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => File::open(path.join(".."))?.sync_all()?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("use a private node directory (0700)"));
        }
        let lock = File::open(path)?;
        lock.try_lock()?;
        // The supervisor and worker inherit this open file description on stdout.
        // Recovery waits for both to close it, including a crash during spawn.
        let output = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path.join("worker-output"))?;
        let metadata = fs::symlink_metadata(path.join("worker-output"))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("expected a private worker output file"));
        }
        output.lock()?;
        output.set_len(0)?;
        let spool = Self {
            dir: path.to_owned(),
            lock,
            output,
            node,
            binding,
        };
        spool.lock.sync_all()?;
        Ok(spool)
    }

    /// Unlink before use so an interrupted worker leaves no named scratch files.
    pub fn scratch(&self) -> io::Result<File> {
        let path = self.dir.join("scratch");
        let f = private(&path)?;
        fs::remove_file(path)?;
        Ok(f)
    }

    pub fn output(&self) -> io::Result<File> {
        let mut output = self.output.try_clone()?;
        output.set_len(0)?;
        output.rewind()?;
        Ok(output)
    }

    pub fn store(&self, record: &Record) -> io::Result<()> {
        let content = match record {
            Record::End(h, body, register) => format!(
                "{}\n{}\n{}\n{}",
                h.claim.run,
                h.key,
                if *register { "register" } else { "end" },
                body
            ),
            Record::Result(h, body) => format!("{}\n{}\nresult\n{}", h.claim.run, h.key, body),
            Record::Exit(c) => format!("{}\n{}\nexit\n", c.run, hex(&c.claim_hash)),
        };
        let tmp = self.dir.join("writing");
        let mut file = private(&tmp)?;
        writeln!(
            file,
            "{}\n{}",
            self.binding,
            hex(&sha256(content.as_bytes()))
        )?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(tmp, self.dir.join("pending"))?;
        self.lock.sync_all()?;
        self.output.set_len(0)
    }

    pub fn load(&self) -> io::Result<Option<Record>> {
        let data = match fs::read_to_string(self.dir.join("pending")) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let (owner, rest) = data.split_once('\n').ok_or_else(invalid)?;
        let (digest, content) = rest.split_once('\n').ok_or_else(invalid)?;
        if owner != self.binding || digest != hex(&sha256(content.as_bytes())) {
            return Err(io::Error::other("wrong node or damaged pending report"));
        }
        let mut lines = content.splitn(4, '\n');
        let mut next = || lines.next().ok_or_else(invalid);
        let (run, key, mode, body) = (next()?, next()?, next()?, next()?);
        uuid(run)?;
        let record = match mode {
            "exit" => {
                if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid());
                }
                let mut claim_hash = [0; 32];
                for (i, b) in claim_hash.iter_mut().enumerate() {
                    *b = u8::from_str_radix(&key[2 * i..2 * i + 2], 16).map_err(|_| invalid())?;
                }
                Record::Exit(Claim {
                    node: self.node.clone(),
                    run: RunId::new(run).map_err(|_| invalid())?,
                    claim_hash,
                })
            }
            "end" | "register" => Record::End(
                Held::new(&self.node, run, key)?,
                body.to_owned(),
                mode == "register",
            ),
            "result" => Record::Result(Held::new(&self.node, run, key)?, body.to_owned()),
            _ => return Err(invalid()),
        };
        Ok(Some(record))
    }

    pub fn clear(&self) -> io::Result<()> {
        fs::remove_file(self.dir.join("pending"))?;
        self.lock.sync_all()
    }
}

fn private(path: &Path) -> io::Result<File> {
    match fs::remove_file(path) {
        Ok(()) => (),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}
