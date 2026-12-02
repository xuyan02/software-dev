//! What a transfer does to a local repository: copy its record trees, publish the packs
//! of the other end in this one's format, pack what arrived again, and ask it whether it
//! already holds a record.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use arche_core::pack::PackKind;
use arche_core::{CommitHash, Hash32, ObjectHash, Repository, SymbolHash};

/// Put the records a transfer moved into packs, and say so if that fails.
///
/// What arrived is loose, and this is what makes it a pack: the records are published
/// as a pack of their own, so the cost is what the transfer carried rather than what
/// the repository holds ([`Repository::pack_arrivals`]).
pub(crate) fn repack_quiet(repo: &Repository, context: &str) {
    if let Err(error) = repo.pack_arrivals() {
        eprintln!("arche: repack after {context} failed: {error:#}");
    }
}

fn packed_identity(relative: &str) -> Option<(PackKind, Hash32)> {
    let name = relative.rsplit('/').next()?;
    if relative.starts_with("objects/") {
        ObjectHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Object, hash.0))
    } else if relative.starts_with("symbols/") {
        SymbolHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Symbol, hash.0))
    } else if relative.starts_with("commits/") {
        CommitHash::from_hex(name)
            .ok()
            .map(|hash| (PackKind::Commit, hash.0))
    } else {
        None
    }
}

/// A loose file already present by path, or the same record in a local pack.
///
/// A transfer's listing names records, and a record's name is the whole of what it
/// says: objects, symbols and commits are named after their content, so a local
/// pack that holds that record means the transfer has nothing to do for it. The
/// decision is per record, and that is what makes a transfer cost what the two
/// ends differ by rather than what the repository holds.
///
/// A pack named by a listing is the one name this cannot be decided from: a pack is
/// named after the record set it holds, and this repository's pack holds its own
/// records - the union of what it fetched and what it committed - which in general
/// is not the set the other end stores. Equal names are equal sets; a different
/// name says nothing, so the pack is carried. Only a server that lists the files on
/// disk names packs at all - one that lists records, as this one does, names every
/// record of the pack instead.
pub(crate) fn local_record_exists(repo: &Repository, relative: &str) -> Result<bool> {
    let path = repo.dir().join(relative);
    if let Some(stem) = relative
        .strip_prefix("packs/")
        .and_then(|rest| rest.strip_suffix(".pack"))
    {
        let Ok(expected) = Hash32::from_hex(stem) else {
            return Ok(false);
        };
        if !path.is_file() {
            return Ok(false);
        }
        // A pack written by a version that appended to it without renaming still
        // disagrees with its name, so the file is checked against it rather than
        // trusted for existing.
        return Ok(arche_core::pack::stored_name(&path).is_ok_and(|name| name == expected));
    }
    if path.exists() {
        return Ok(true);
    }
    let Some((kind, hash)) = packed_identity(relative) else {
        return Ok(false);
    };
    repo.has_packed_record(kind, hash)
}

/// Copy the record trees of `from` into `to`, with the packs published rather than copied.
///
/// A record is stored under the hash of what it holds, so copying the file of an object,
/// symbol or commit to the same relative path *is* the transfer: what arrives under that
/// name is that record, whichever repository it came from.
///
/// A pack is not: its format belongs to the repository that holds it, so a pack copied
/// byte for byte from a repository prepared the other way (one holding v1 packs for a
/// server that cannot read the v2 one) would be a record `to` cannot serve, while the
/// transfer reports success. Packs therefore go through the publication a transport's
/// arrival goes through ([`Repository::publish_packs_of`]), which stores each record set
/// under the name it earns and writes it in the format `to` holds.
pub(crate) fn copy_record_trees(from: &Repository, to: &Repository) -> Result<()> {
    for name in ["objects", "symbols", "commits"] {
        copy_tree(&from.dir().join(name), &to.dir().join(name))?;
    }
    to.publish_packs_of(from)?;
    Ok(())
}

pub(crate) fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if !from.exists() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&source, &target)?;
        } else if !target.exists() {
            fs::copy(&source, &target)
                .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
        }
    }
    Ok(())
}
