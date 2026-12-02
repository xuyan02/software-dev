//! The record listing a transfer reads: who can serve what, named once.
//!
//! A listing is a statement about the whole repository - every commit one branch
//! reaches and every object of their snapshots, or every record the repository
//! holds - so computing it reads the commit chain, the record trees and every pack
//! index. The answer is served one page at a time
//! ([`crate::protocol::LISTING_PAGE_BYTES`]), because a repository's listing grows
//! with the repository and one response must not. Computing it again for every page
//! would turn the cost of a transfer into "pages × records": the page size bounds
//! one answer, but the number of pages is a property of the repository, so a client
//! that reads a listing would make the server walk the whole history once per page
//! it reads - and that walk is the expensive half, not the memory of one answer.
//!
//! The listing of one repository content is therefore computed once and kept, keyed
//! by a version of the repository that is cheap to read: the record set's own
//! version ([`crate::records`], one small read - the trees a record lives in cannot
//! answer it, because a record is added inside a fanout leaf directory and a repack
//! changes a pack file in place) and, for a branch, the commit the branch names. A
//! page of a listing is a slice of that answer, so reading `n` pages costs one walk
//! and `n` slices, and the total cost of a transfer is back to O(records). A writer
//! that changes the repository records the change, so the next listing is computed
//! from what is there; the cache can only ever be older than the repository, never
//! disagree with a version it says it was computed for.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;

use crate::ancestry::{Ancestry, Repeat};
use crate::hash::{CommitHash, Hash32};
use crate::object::repo::Repository;
use crate::pack::PackKind;
use crate::records;
use crate::util::list_files;

/// What one listing covers: every record a repository holds, or the records one
/// branch reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingScope {
    All,
    Branch(String),
}

impl ListingScope {
    /// The branch this listing is computed from, if any.
    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Branch(branch) => Some(branch),
        }
    }
}

/// The state of a repository a listing is valid for.
///
/// The record set is content addressed and never changes in place - a record is
/// written once under its own name - but the *set* of them changes with every
/// publication, repack and collection pass, and none of the directories they live
/// under says so: a record is added or removed inside a three-level fanout
/// directory, and a repack appends to a pack and republishes it under the same or a
/// new name, which leaves the pack directory's stamp alone. The record set
/// therefore carries its own version, which every producer records ([`records`]),
/// and reading it is one read of that file. For a branch the tip is part of it as well: the
/// chain a branch listing names is the one that tip reaches, and a ref update is a
/// rename over a file, which is not a change of the record set.
///
/// Nothing here reads a record: one read of the version file and one ref read say
/// whether the names can have changed, which is what makes it affordable to check on
/// every request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    tip: Option<CommitHash>,
    records: records::Version,
}

impl Version {
    fn of(repo: &Repository, scope: &ListingScope) -> Result<Self> {
        let tip = match scope {
            ListingScope::All => None,
            ListingScope::Branch(branch) => repo.ref_hash(&format!("refs/heads/{branch}"))?,
        };
        Ok(Self {
            tip,
            records: records::version(repo.dir()),
        })
    }
}

/// One repository's listing, as it was computed from one version.
struct CacheEntry {
    repo: PathBuf,
    scope: ListingScope,
    version: Version,
    names: Arc<Vec<String>>,
}

/// How many repositories or branches one process keeps a listing for.
///
/// A server opens a repository per request, so the listing has to live outside the
/// instance that computed it; this is what keeps a busy `arche serve` from growing
/// with every repository it serves. Entries are dropped oldest first, and a dropped
/// listing is simply computed again.
const CACHE_ENTRIES: usize = 16;

static CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());

fn cached(repo: &Repository, scope: &ListingScope, version: &Version) -> Option<Arc<Vec<String>>> {
    let entries = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let found = entries.iter().find(|entry| {
        entry.repo == repo.dir() && &entry.scope == scope && &entry.version == version
    });
    found.map(|entry| Arc::clone(&entry.names))
}

fn store(repo: &Repository, scope: ListingScope, version: Version, names: Arc<Vec<String>>) {
    let mut entries = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    entries.retain(|entry| !(entry.repo == repo.dir() && entry.scope == scope));
    if entries.len() >= CACHE_ENTRIES {
        entries.remove(0);
    }
    entries.push(CacheEntry {
        repo: repo.dir().to_path_buf(),
        scope,
        version,
        names,
    });
}

/// Every record one repository holds, under the path a transfer asks it for.
///
/// A record is named after its content - objects, symbols and commits by their
/// hash - and a pack is only the file the records are stored in: every push
/// repacks, which moves the records into the pack and removes the files they were
/// stored under. A listing of the files on disk therefore names the pack rather
/// than the records inside it, and a pack's name is the hash of the record *set* it
/// holds, not a list of it - nothing can be asked whether one of its records is
/// here. What a transfer has to answer is exactly that question, so every record is
/// listed under its own name, loose or packed, and served through that same path by
/// [`Repository::record_bytes`].
///
/// Packs are not listed: a pack that is not a record of its own (one a bundle
/// carried) is not something a fetch can use, and the records of the pack this
/// repository stores are named here individually.
pub(crate) fn all(repo: &Repository) -> Result<Arc<Vec<String>>> {
    let scope = ListingScope::All;
    let version = Version::of(repo, &scope)?;
    if let Some(names) = cached(repo, &scope, &version) {
        return Ok(names);
    }
    let mut files = Vec::new();
    for (directory, kind) in [
        ("objects", PackKind::Object),
        ("symbols", PackKind::Symbol),
        ("commits", PackKind::Commit),
    ] {
        for hash in record_hashes(repo, directory, kind)? {
            files.push(relative_record(directory, hash));
        }
    }
    files.sort();
    files.dedup();
    let names = Arc::new(files);
    // The listing is kept only if the repository did not move under the walk: an
    // answer computed from two versions is not the answer of either, and a later
    // request that sees the version it claims would be served a listing that may
    // miss a name. A changed repository simply computes it again.
    if Version::of(repo, &scope)? == version {
        store(repo, scope, version, Arc::clone(&names));
    }
    Ok(names)
}

/// Transferable record paths needed by one branch, or `None` when the repository
/// has no such branch.
///
/// Only the branch commit chain, its snapshot objects and the symbol store are
/// listed. Pack files are intentionally omitted: objects that live in a pack are
/// served through their virtual loose path by [`Repository::record_bytes`].
///
/// All three kinds are therefore listed by hash, not by scanning the directory they
/// are stored in: a repack moves loose records into a pack and removes them - every
/// push repacks - so a scan of `symbols/` only sees the records that happen to
/// still be loose. [`Repository::record_bytes`] serves a packed record through the
/// same virtual path, which is what makes the listing usable by a fetch.
///
/// The branch is read once, here: `None` is the answer "this repository has no such
/// branch", and it is the listing that gives it. A caller that checked the ref
/// itself before asking would read it twice, and a branch another client deletes
/// between the two reads - Foundry deletes one after every merge - would then turn a
/// `pull` of that branch into a failed request instead of the "nothing of it to
/// carry" the same event means in the ref listing
/// ([`crate::protocol::BRANCH_NOT_FOUND`]). An error is therefore only about
/// records that could not be read, and never about a branch that is gone.
pub(crate) fn branch(repo: &Repository, branch: &str) -> Result<Option<Arc<Vec<String>>>> {
    let scope = ListingScope::Branch(branch.to_owned());
    let version = Version::of(repo, &scope)?;
    let Some(head) = version.tip else {
        return Ok(None);
    };
    if let Some(names) = cached(repo, &scope, &version) {
        return Ok(Some(names));
    }
    let mut files = branch_files(repo, head)?;
    // The symbols are the one part of a branch listing that is not reached through
    // its commit chain, and they are listed from the same content-addressed set as
    // every other record.
    for hash in record_hashes(repo, "symbols", PackKind::Symbol)? {
        files.push(relative_record("symbols", hash));
    }
    files.sort();
    files.dedup();
    let names = Arc::new(files);
    // As in `all`: a listing is kept only for the version it was computed from, and
    // a branch that moved (or records that changed) under the walk is listed again
    // next time instead of answering for a version it does not describe.
    if Version::of(repo, &scope)? == version {
        store(repo, scope, version, Arc::clone(&names));
    }
    Ok(Some(names))
}

/// The commits one branch reaches and the objects of their snapshots.
fn branch_files(repo: &Repository, head: CommitHash) -> Result<Vec<String>> {
    let mut commits = HashSet::new();
    let mut objects = HashSet::new();
    {
        // The chain is read once, with the bound every other walk of a history is
        // read with: its length is chosen by the other end that uploaded it, and a
        // loop in it is not a history to list either. The walk's own set is the set
        // of commits the listing names.
        let mut walk = Ancestry::new(repo, head, &mut commits, Repeat::Refuse);
        while let Some((_, commit)) = walk.next_commit()? {
            for (_, object) in commit.objects {
                objects.insert(object);
            }
        }
    }
    let mut files = Vec::with_capacity(commits.len() + objects.len());
    for hash in commits {
        files.push(relative_record("commits", hash.0));
    }
    for hash in objects {
        files.push(relative_record("objects", hash.0));
    }
    Ok(files)
}

/// The record path a record is stored and asked for under.
pub(crate) fn relative_record(directory: &str, hash: Hash32) -> String {
    let hex = hash.to_hex();
    format!("{directory}/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// The hashes of the records of `kind` stored under `directory`, loose or in a
/// pack.
///
/// A record tree is scanned for the names of the files in it, and the packs are
/// asked for the records of that kind they hold: a repack moves loose records into
/// a pack and removes them, so the files under `directory` are only the records
/// that happen to still be loose.
fn record_hashes(repo: &Repository, directory: &str, kind: PackKind) -> Result<HashSet<Hash32>> {
    let mut hashes = HashSet::new();
    for path in list_files(&repo.dir().join(directory))? {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Ok(hash) = Hash32::from_hex(name) {
            hashes.insert(hash);
        }
    }
    hashes.extend(crate::pack::hashes(repo.dir(), kind)?);
    Ok(hashes)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tempfile::TempDir;

    use super::*;
    use crate::hash::SymbolHash;

    /// The point of the cache: the pages of one listing come from one computation.
    /// Two listings of a repository that has not changed are the same answer - the
    /// same `Arc`, so a server's second page is a slice rather than another walk of
    /// the branch - and a repository that gained a commit is listed again from the
    /// tip it has now.
    #[test]
    fn a_listing_is_computed_once_per_repository_content() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let first = repo.branch_record_listing("main").unwrap().unwrap();
        let second = repo.branch_record_listing("main").unwrap().unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "a second page walked the branch again"
        );

        let all = repo.all_record_listing().unwrap();
        let all_again = repo.all_record_listing().unwrap();
        assert!(Arc::ptr_eq(&all, &all_again));

        // A commit moves the branch's tip, so the branch listing is a new one; the
        // record trees gained records, so the whole listing is new as well.
        repo.create_technical_system("kept").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("kept", false).unwrap();
        let third = repo.branch_record_listing("main").unwrap().unwrap();
        assert!(
            !Arc::ptr_eq(&first, &third),
            "a moved branch was answered from a listing computed before the move"
        );
        let all_after = repo.all_record_listing().unwrap();
        assert!(
            !Arc::ptr_eq(&all, &all_after),
            "a listing did not see the records a commit added"
        );
    }

    /// A repository with no such branch is an answer, and it does not hide a branch
    /// that appears later: the next call lists what is there.
    #[test]
    fn a_branch_that_appears_is_listed() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        assert!(repo.branch_record_listing("later").unwrap().is_none());
        repo.set_ref("refs/heads/later", repo.head_commit().unwrap())
            .unwrap();
        assert!(repo.branch_record_listing("later").unwrap().is_some());
    }

    /// A record added to a leaf directory that already holds one is a change of the
    /// listing, although nothing above the leaf moves: records live under
    /// `<tree>/<aa>/<bb>/<hash>`, so the tree root only changes when a new `<aa>`
    /// appears, and a listing that keyed on it would answer with what it computed
    /// before the record was written.
    #[test]
    fn a_record_added_to_a_leaf_directory_is_listed() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let (first, second) = symbols_sharing_a_leaf_directory();
        repo.intern(&first).unwrap();
        let before = repo.all_record_listing().unwrap();
        assert!(
            !before.contains(&symbol_record(&second)),
            "the second symbol is not there yet"
        );
        // The directory `symbols/<aa>/<bb>` of the second symbol already exists: the
        // first one made it. Only the record set itself changed.
        repo.intern(&second).unwrap();
        let after = repo.all_record_listing().unwrap();
        assert!(
            after.contains(&symbol_record(&second)),
            "a listing did not see a record added to a directory that was already there"
        );
        assert!(
            !Arc::ptr_eq(&before, &after),
            "a listing was answered from a version that does not describe the records"
        );
    }

    /// Two symbol texts whose record paths share the leaf directory
    /// `symbols/<aa>/<bb>`: writing the second one changes no directory above it, so
    /// a version built from directory stamps cannot see it.
    fn symbols_sharing_a_leaf_directory() -> (String, String) {
        let mut seen = std::collections::HashMap::new();
        // A leaf is named by four hex digits, so a repeat is expected within a few
        // hundred tries; the bound only keeps a broken hash from looping.
        for index in 0..20_000u32 {
            let text = format!("shared-leaf-{index}");
            let hex = SymbolHash::of(&text).to_hex();
            if let Some(first) = seen.insert(hex[..4].to_owned(), text.clone()) {
                return (first, text);
            }
        }
        panic!("no two symbols shared a leaf directory");
    }

    fn symbol_record(text: &str) -> String {
        relative_record("symbols", SymbolHash::of(text).0)
    }
}
