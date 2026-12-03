use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::hash::SymbolHash;
use crate::pack::PackKind;
use crate::records::Operation;
use crate::store::stored_record;
use crate::util::{fanout_path, write_atomic};

#[derive(Debug, Clone)]
pub struct SymbolStore {
    root: PathBuf,
    tmp: PathBuf,
    /// The record set this store writes into: its names are records a listing names, so a
    /// name it gains is a change of that set ([`crate::records::Operation`]).
    records: Arc<Operation>,
}

impl SymbolStore {
    pub fn new(root: PathBuf, tmp: PathBuf, records: Arc<Operation>) -> Self {
        Self { root, tmp, records }
    }

    pub fn hash(text: &str) -> SymbolHash {
        SymbolHash::of(text)
    }

    /// The name `text` is stored under, or [`SymbolHash::ZERO`] when this repository does
    /// not hold it.
    ///
    /// A symbol the record set has is one, wherever it is stored: in its own file, or as a
    /// record of a pack after a repack. Asking the loose tree alone reads every packed name
    /// as a name the repository does not hold, and makes [`Self::intern`] write it again -
    /// a loose copy beside the pack, one fsync per name per edit, and a change of the
    /// record set's version for a publication of nothing
    /// ([`crate::store`] has the same judgement for objects and commits).
    pub fn find(&self, text: &str) -> Result<SymbolHash> {
        let hash = Self::hash(text);
        if stored_record(&self.root, PackKind::Symbol, hash.0)? {
            Ok(hash)
        } else {
            Ok(SymbolHash::ZERO)
        }
    }

    pub fn intern(&self, text: &str) -> Result<SymbolHash> {
        let hash = Self::hash(text);
        // A name the store already holds this text under is a write of nothing - in its own file or
        // in a pack - and a name it holds something else under is a symbol no read can serve
        // ([`crate::store::holds_the_record`]): the text is written there, which is what repairs it.
        if crate::store::holds_the_record(&self.root, PackKind::Symbol, hash.0, text.as_bytes())? {
            return Ok(hash);
        }
        let path = fanout_path(&self.root, hash.0);
        // The record set gained a name, and the fanout directory it landed in already
        // existed in most cases: the operation this write belongs to records that once for
        // all of its records ([`crate::records::Operation`]).
        self.records
            .writing(|| write_atomic(&path, text.as_bytes(), &self.tmp))?;
        Ok(hash)
    }

    pub fn resolve(&self, hash: SymbolHash) -> Result<String> {
        let path = fanout_path(&self.root, hash.0);
        match fs::read(&path) {
            Ok(bytes) => String::from_utf8(bytes).context("symbol is not UTF-8"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let base = self.root.parent().context("symbol store has no parent")?;
                let payload = crate::pack::find(base, crate::pack::PackKind::Symbol, hash.0)?
                    .with_context(|| format!("symbol {} not found", hash.to_hex()))?;
                String::from_utf8(payload).context("symbol is not UTF-8")
            }
            Err(error) => Err(error).with_context(|| format!("read symbol {}", hash.to_hex())),
        }
    }

    pub fn path(&self, hash: SymbolHash) -> PathBuf {
        fanout_path(&self.root, hash.0)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}
