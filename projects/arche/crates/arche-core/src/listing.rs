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
//! version ([`crate::records`], one small read - no one directory a record lives in
//! can answer it, because a record is added inside a fanout leaf directory and a
//! publication or a collection pass changes the record trees and the pack directory
//! both) and, for a branch, the commit the branch names. A
//! page of a listing is a slice of that answer, so reading `n` pages costs one walk
//! and `n` slices, and the total cost of a transfer is back to O(records). A writer
//! that changes the repository records the change, so the next listing is computed
//! from what is there; the cache can only ever be older than the repository, never
//! disagree with a version it says it was computed for.
//!
//! The version alone does not say that, though, while a writer is in the middle of
//! changing the record set: an operation over many records records one change for all of
//! them ([`records::Operation`]), so a listing computed while it runs describes a record
//! set halfway between the version before the operation and the one after it - which is
//! neither, and is the state that would name a record a collection pass has just removed.
//! The version therefore also carries how many operations are changing the record set
//! ([`records::Version::settled`]), and an answer computed while one runs is served
//! without being kept, as is one whose walk spans an operation: a transfer that re-reads
//! a listing because a name it named is gone depends on that read being a fresh walk.
//!
//! What is kept is bounded by the names it holds and not by how many repositories or
//! branches have been listed ([`CACHE_BYTES`]): a listing's size is the record count of
//! the other end's repository, so "one entry per repository" bounds nothing about the
//! memory - `arche serve` serves every repository under its root and Foundry hosts it
//! in-process. The symbol part is shared between every listing of one repository
//! ([`RecordListing`]) instead of being copied into each branch's entry, so a branch
//! costs the records it reaches and one `Arc`. A listing whose names cost more than the
//! budget is served without being kept, exactly like one whose repository moved under
//! the walk: it is computed again per page rather than held for the life of the process.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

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
/// publication, repack and collection pass, and no one directory says so: a record
/// is added or removed inside a three-level fanout directory, and a publication or a
/// collection pass changes the packs directory and the trees of the records it moved
/// together, so reading "what is there" is a walk of all of them. The record set
/// therefore carries its own version, which every producer records ([`records`]),
/// and reading it is one read of that file. For a branch the tip is part of it as well: the
/// chain a branch listing names is the one that tip reaches, and a ref update is a
/// rename over a file, which is not a change of the record set.
///
/// `settled` is the other half of the answer, and it is why an answer computed while an
/// operation runs is never kept: an operation records one change for all the records it
/// moves ([`records::Operation`]), so between the first record it moves and the end of it
/// the version names a state the record set is no longer in, and a listing computed then
/// describes neither the state before the operation nor the one after it. Such a listing
/// answers its request but is not stored, and a listing whose version was settled when it
/// was read but not when it was stored is not stored either: a repository that moved
/// under the walk has no answer of its own ([`store`]). Both halves come out of the same
/// read of the version file, so this costs no lock and no second read.
///
/// Nothing here reads a record: one read of the version file and one read of the ref say
/// whether the names can have changed, which is what makes it affordable to check on every
/// request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    tip: Option<CommitHash>,
    records: records::Version,
    settled: bool,
}

impl Version {
    fn of(repo: &Repository, scope: &ListingScope) -> Result<Self> {
        let tip = match scope {
            ListingScope::All => None,
            ListingScope::Branch(branch) => repo.ref_hash(&format!("refs/heads/{branch}"))?,
        };
        let records = records::version(repo.dir());
        // Read out of the version itself, so the record set this answer is keyed on and the
        // answer "nothing is changing it" are about one moment: no operation can start and
        // end between two reads and leave a settled answer behind that belongs to it.
        let settled = records.settled(repo.dir());
        Ok(Self {
            tip,
            records,
            settled,
        })
    }
}

/// A listing, in the order a page serves it.
///
/// A listing is one sorted sequence of names - [`crate::protocol::listing_page`] pages by
/// comparing each name with the cursor - and it is made of parts that sort one after the
/// other: every name under `commits/` and `objects/` of the scope, then every name under
/// `symbols/`. The symbol part is the same for every listing of one repository (a branch
/// listing names every symbol, exactly as the listing of every record does), so it is
/// held once and shared here instead of being copied into each branch's listing: one walk
/// of the symbol store and one `Arc`, however many branches the repository lists.
#[derive(Debug)]
pub struct RecordListing {
    /// The commits the scope reaches and the objects of their snapshots, or every
    /// commit and object record the repository holds.
    scope: Arc<Vec<String>>,
    /// Every symbol record the repository holds.
    symbols: Arc<Vec<String>>,
}

impl RecordListing {
    fn of(scope: Arc<Vec<String>>, symbols: Arc<Vec<String>>) -> Self {
        Self { scope, symbols }
    }

    /// The names of this listing, in the order a page serves them: sorted within each
    /// part, and `commits/` and `objects/` sort before `symbols/`.
    pub fn iter(&self) -> impl Iterator<Item = &str> + '_ {
        self.iter_after(None)
    }

    /// The names of this listing that come after `after`, in the order a page serves them.
    ///
    /// A page is cut after a cursor, and a cursor names a place in a sequence that is sorted
    /// ([`Self::iter`]), so the place is found by bisecting the two parts instead of walking
    /// the listing up to it. Walking would cost one page the names before its cursor, which
    /// makes a transfer whose pages follow each other cost pages × records - the cost
    /// paging exists to avoid ([`crate::protocol::LISTING_PAGE_BYTES`]) - and that cost
    /// lands on every page of every `clone`, `fetch` and `pull`, including the pages served
    /// from the cache.
    pub fn iter_after(&self, after: Option<&str>) -> impl Iterator<Item = &str> + '_ {
        let (scope, symbols) = match after {
            None => (0, 0),
            Some(after) => (
                self.scope.partition_point(|name| name.as_str() <= after),
                self.symbols.partition_point(|name| name.as_str() <= after),
            ),
        };
        self.scope[scope..]
            .iter()
            .map(String::as_str)
            .chain(self.symbols[symbols..].iter().map(String::as_str))
    }

    /// How many records this listing names.
    pub fn len(&self) -> usize {
        self.scope.len() + self.symbols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.scope.is_empty() && self.symbols.is_empty()
    }

    /// Whether this listing names `name`.
    ///
    /// Both parts are sorted ([`Self::iter`]), so this is a binary search in each of them and
    /// not a walk of the listing. It is asked once per record a transfer compares, which is
    /// why the walk was the wrong cost: the same listing is asked about many names, and the
    /// module exists to keep a transfer's cost at records rather than names × records.
    pub fn contains(&self, name: &str) -> bool {
        let find = |names: &[String]| {
            names
                .binary_search_by(|listed| listed.as_str().cmp(name))
                .is_ok()
        };
        find(&self.scope) || find(&self.symbols)
    }
}

/// Which names one cache entry holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    /// The commits and objects of one scope.
    Scope(ListingScope),
    /// Every symbol record of the repository: the part every listing of it shares.
    Symbols,
}

impl Part {
    /// The scope this part is computed for: the answer to "have these names changed?" is
    /// the version of that scope ([`Version::of`]).
    fn scope(&self) -> ListingScope {
        match self {
            Self::Scope(scope) => scope.clone(),
            Self::Symbols => ListingScope::All,
        }
    }
}

/// One cached name list, and the version of the repository it was computed from.
struct CacheEntry {
    repo: PathBuf,
    part: Part,
    version: Version,
    names: Arc<Vec<String>>,
    /// What this entry is charged against [`CACHE_BYTES`].
    cost: usize,
}

/// How much memory one process keeps for record listings.
///
/// A listing's size is the number of records the other end's repository holds, and one
/// request is enough to make it exist - so a cache bounded by "how many repositories or
/// branches" is bounded by nothing about what it holds: one branch can be a million
/// names, and sixteen such entries are a gigabyte of names kept for repositories no
/// request is reading (`arche serve` serves every repository under its root, and Foundry
/// hosts that server inside the process that runs everything else). The bound is
/// therefore in names, charged as the bytes they cost, and it is the whole process's:
/// entries of every repository share it, and the oldest is dropped first.
///
/// It is one listing-answer's worth: a page is
/// [`crate::protocol::LISTING_PAGE_BYTES`] of names, and a listing a client accepts whole
/// is bounded by that same order. What fits is kept, so a transfer's pages are slices of
/// one walk; a repository whose names cost more than this has its listing computed again
/// per page instead of held for as long as the process runs. That is the trade the bound
/// makes, and it is the one every other bound in this crate makes: a size decided by the
/// other end does not become memory this process keeps.
const CACHE_BYTES: usize = 64 * 1024 * 1024;

/// What one name costs besides its bytes: the `String` header that owns it.
const NAME_COST: usize = std::mem::size_of::<String>();

/// The most entries the cache keeps, whatever the budget allows.
///
/// A name list is charged as the bytes it holds, and a list of no names holds none - so the
/// budget alone would let an unbounded number of empty (or nearly empty) entries exist, one
/// per branch of every repository the server has answered for. Each entry also carries the
/// repository path and the branch it was computed for, and every lookup and every write walks
/// the entries: this is the count that keeps that walk and that fixed cost bounded.
const MAX_ENTRIES: usize = 4096;

/// What a name list is charged against [`CACHE_BYTES`]: the names, and the entry that keeps
/// them.
fn cost_of(repo: &Repository, part: &Part, names: &[String]) -> usize {
    let branch = match part.scope() {
        ListingScope::Branch(branch) => branch.len(),
        ListingScope::All => 0,
    };
    std::mem::size_of::<CacheEntry>()
        + repo.dir().as_os_str().len()
        + branch
        + std::mem::size_of::<Vec<String>>()
        + names
            .iter()
            .map(|name| name.len() + NAME_COST)
            .sum::<usize>()
}

/// The process-wide cache of [`RecordListing`] parts.
///
/// It holds the parts a listing is made of, not the listing: the symbols of a repository
/// are one entry however many branches name them.
struct Cache {
    entries: Vec<CacheEntry>,
    /// What the entries together are charged against the budget.
    bytes: usize,
    /// How many bytes of names this cache may hold ([`CACHE_BYTES`] for the one this
    /// process uses; a test makes one with a budget it can fill).
    budget: usize,
}

impl Cache {
    const fn new() -> Self {
        Self::with_budget(CACHE_BYTES)
    }

    const fn with_budget(budget: usize) -> Self {
        Self {
            entries: Vec::new(),
            bytes: 0,
            budget,
        }
    }

    fn get(&self, repo: &Repository, part: &Part, version: &Version) -> Option<Arc<Vec<String>>> {
        self.entries
            .iter()
            .find(|entry| {
                entry.repo == repo.dir() && &entry.part == part && &entry.version == version
            })
            .map(|entry| Arc::clone(&entry.names))
    }

    /// Keep `names` as the answer for `part` at `version`, dropping what has to go.
    ///
    /// A name list larger than the whole budget is not kept: holding it would make the
    /// bound a suggestion, and what it costs is exactly what the bound is for - a size
    /// chosen by the other end, kept for as long as this process runs.
    fn put(&mut self, repo: &Repository, part: Part, version: Version, names: Arc<Vec<String>>) {
        let cost = cost_of(repo, &part, &names);
        let mut bytes = self.bytes;
        self.entries.retain(|entry| {
            let replace = entry.repo == repo.dir() && entry.part == part;
            if replace {
                bytes -= entry.cost;
            }
            !replace
        });
        self.bytes = bytes;
        if cost > self.budget {
            return;
        }
        while self.bytes + cost > self.budget || self.entries.len() >= MAX_ENTRIES {
            if self.entries.is_empty() {
                break;
            }
            let evicted = self.entries.remove(0);
            self.bytes -= evicted.cost;
        }
        self.bytes += cost;
        self.entries.push(CacheEntry {
            repo: repo.dir().to_path_buf(),
            part,
            version,
            names,
            cost,
        });
    }
}

static CACHE: Mutex<Cache> = Mutex::new(Cache::new());

fn locked() -> MutexGuard<'static, Cache> {
    // A poisoned lock cannot mean the names are wrong - a panic elsewhere is not a
    // reason to fail a listing - so the cache is used as it stands, exactly like the
    // snapshot cache in the repository.
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cached(repo: &Repository, part: &Part, version: &Version) -> Option<Arc<Vec<String>>> {
    locked().get(repo, part, version)
}

/// Store a name list, if the repository did not move under the walk that produced it.
///
/// An answer computed from two versions is not the answer of either, and a later request
/// that sees the version it claims would be served names that may miss a record. A
/// changed repository simply computes it again.
///
/// A record set an operation is changing is not one an answer can be kept for either,
/// however steady its version looks: the operation records one change for all the records
/// it moves ([`records::Operation`]), so a walk that ran across a collection pass names
/// records the pass removed as well as ones it left, and no later request would be able to
/// tell that answer from one computed on the settled record set. Both of the checks below
/// are about the same thing - the version read here has to be the version the answer is for
/// *and* a version nothing is changing - so the unsettled answer is dropped even when the
/// numbers match. Caching is the optimisation; the fresh walk is what a transfer repairs a
/// removed name with.
fn store(repo: &Repository, part: Part, version: &Version, names: &Arc<Vec<String>>) -> Result<()> {
    if !version.settled {
        return Ok(());
    }
    if Version::of(repo, &part.scope())? != *version {
        return Ok(());
    }
    locked().put(repo, part, version.clone(), Arc::clone(names));
    Ok(())
}

/// Sort and deduplicate the names of one part.
fn sort_names(names: &mut Vec<String>) {
    names.sort();
    names.dedup();
}

/// Every record one repository holds, under the path a transfer asks it for.
///
/// A record is named after its content - objects, symbols and commits by their
/// hash - and a pack is only the file the records are stored in: every push
/// repacks, which moves the records into a pack and removes the files they were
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
pub(crate) fn all(repo: &Repository) -> Result<Arc<RecordListing>> {
    let scope = ListingScope::All;
    let part = Part::Scope(scope.clone());
    let version = Version::of(repo, &scope)?;
    // The symbol part is the same for every listing of this repository: it is looked up
    // (or walked) once here, and a branch listing names the same `Arc`.
    let symbols = symbols(repo)?;
    let names = match cached(repo, &part, &version) {
        Some(names) => names,
        None => {
            let mut files = Vec::new();
            for (directory, kind) in [("objects", PackKind::Object), ("commits", PackKind::Commit)]
            {
                for hash in record_hashes(repo, directory, kind)? {
                    files.push(relative_record(directory, hash));
                }
            }
            sort_names(&mut files);
            let names = Arc::new(files);
            store(repo, part, &version, &names)?;
            names
        }
    };
    Ok(Arc::new(RecordListing::of(names, symbols)))
}

/// Every symbol record one repository holds, under the path a transfer asks it for.
///
/// The symbols are the one part of a listing that no branch's commit chain reaches, and
/// it is the same for every listing of one repository: a branch listing names all of
/// them, and so does the listing of every record. It is therefore computed (and kept)
/// once per record-set version and shared by every listing that names it, rather than
/// walked and copied once per branch.
///
/// It is also what a push sends of the symbol store: symbols are small and shared
/// across branches, so a push carries all of them and only the commits and objects the
/// branch it publishes reaches. This is the whole of that set, under the names
/// [`Repository::record_bytes`] serves, so a push reads exactly what it sends.
pub(crate) fn symbols(repo: &Repository) -> Result<Arc<Vec<String>>> {
    let part = Part::Symbols;
    let version = Version::of(repo, &part.scope())?;
    if let Some(names) = cached(repo, &part, &version) {
        return Ok(names);
    }
    let mut files = Vec::new();
    for hash in record_hashes(repo, "symbols", PackKind::Symbol)? {
        files.push(relative_record("symbols", hash));
    }
    sort_names(&mut files);
    let names = Arc::new(files);
    store(repo, part, &version, &names)?;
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
pub(crate) fn branch(repo: &Repository, branch: &str) -> Result<Option<Arc<RecordListing>>> {
    let scope = ListingScope::Branch(branch.to_owned());
    let part = Part::Scope(scope.clone());
    let version = Version::of(repo, &scope)?;
    let Some(head) = version.tip else {
        return Ok(None);
    };
    let symbols = symbols(repo)?;
    let names = match cached(repo, &part, &version) {
        Some(names) => names,
        None => {
            let mut files = branch_files(repo, head)?;
            sort_names(&mut files);
            let names = Arc::new(files);
            store(repo, part, &version, &names)?;
            names
        }
    };
    Ok(Some(Arc::new(RecordListing::of(names, symbols))))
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
///
/// `directory` is one of the record trees a listing names (`commits`, `objects`,
/// `symbols`), and the path is the one [`Repository::record_bytes`] serves a loose or
/// packed record through - which is what makes it the address a listing and a push use.
pub fn relative_record(directory: &str, hash: Hash32) -> String {
    let hex = hash.to_hex();
    format!("{directory}/{}/{}/{}", &hex[..2], &hex[2..4], hex)
}

/// The record a listing's name stands for: the kind of record the tree stores, and the hash the name
/// spells.
///
/// [`relative_record`] writes this shape, and it is the shape [`Repository::record_bytes`] serves, so
/// this is the one reading of a name back into the record it addresses: a transfer that was handed a
/// name asks what stands under it with the record that name is, and not by matching the name against a
/// tree of its own. `None` is a name that is not a record of one of the three trees - a pack, or
/// something a listing of another kind named.
pub fn record_named(relative: &str) -> Option<(PackKind, Hash32)> {
    let (directory, rest) = relative.split_once('/')?;
    let kind = match directory {
        "objects" => PackKind::Object,
        "symbols" => PackKind::Symbol,
        "commits" => PackKind::Commit,
        _ => return None,
    };
    let name = rest.rsplit('/').next()?;
    let hash = Hash32::from_hex(name).ok()?;
    Some((kind, hash))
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
    /// Two listings of a repository that has not changed are the same answer - the same
    /// name lists, so a server's second page is a slice rather than another walk of the
    /// branch - and a repository that gained a commit is listed again from the tip it
    /// has now.
    #[test]
    fn a_listing_is_computed_once_per_repository_content() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let first = repo.branch_record_listing("main").unwrap().unwrap();
        let second = repo.branch_record_listing("main").unwrap().unwrap();
        assert!(
            Arc::ptr_eq(&first.scope, &second.scope),
            "a second page walked the branch again"
        );
        assert!(
            Arc::ptr_eq(&first.symbols, &second.symbols),
            "a second page walked the symbol store again"
        );

        let all = repo.all_record_listing().unwrap();
        let all_again = repo.all_record_listing().unwrap();
        assert!(Arc::ptr_eq(&all.scope, &all_again.scope));
        assert!(Arc::ptr_eq(&all.symbols, &all_again.symbols));

        // A commit moves the branch's tip, so the branch listing is a new one; the
        // record trees gained records, so the whole listing is new as well.
        repo.create_technical_system("kept").unwrap();
        repo.add_all().unwrap();
        repo.commit_index("kept", false).unwrap();
        let third = repo.branch_record_listing("main").unwrap().unwrap();
        assert!(
            !Arc::ptr_eq(&first.scope, &third.scope),
            "a moved branch was answered from a listing computed before the move"
        );
        let all_after = repo.all_record_listing().unwrap();
        assert!(
            !Arc::ptr_eq(&all.scope, &all_after.scope),
            "a listing did not see the records a commit added"
        );
        assert!(
            !Arc::ptr_eq(&all.symbols, &all_after.symbols),
            "the symbol part was answered from a record set it was computed before"
        );
    }

    /// The symbol part is one answer for the whole repository, not one per branch: a
    /// repository with two branches walks its symbol store once, and every listing of
    /// it names the same symbol list.
    #[test]
    fn branches_share_one_symbol_list() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.intern("shared-symbol").unwrap();
        let head = repo.head_commit().unwrap();
        repo.set_ref("refs/heads/second", head).unwrap();
        let first = repo.branch_record_listing("main").unwrap().unwrap();
        let second = repo.branch_record_listing("second").unwrap().unwrap();
        assert!(
            Arc::ptr_eq(&first.symbols, &second.symbols),
            "each branch walked (and copied) the symbol store"
        );
        let all = repo.all_record_listing().unwrap();
        assert!(Arc::ptr_eq(&first.symbols, &all.symbols));
    }

    /// What the cache is bounded by: the names it holds, not the number of repositories
    /// or branches that were listed. A listing is charged the bytes its names cost, the
    /// oldest entry makes room for the newest, and one larger than the whole budget is
    /// not kept at all.
    #[test]
    fn the_cache_is_bounded_by_the_names_it_holds() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let name = |index: usize| format!("objects/{index:02x}/00/{}", "a".repeat(40));
        let symbols = Part::Symbols;
        let all = Part::Scope(ListingScope::All);
        let branch = Part::Scope(ListingScope::Branch("main".into()));
        // Each entry as `put` charges it: its names plus the entry, the repository path and
        // the branch it is computed for.
        let symbols_cost = cost_of(&repo, &symbols, &[name(1)]);
        let all_cost = cost_of(&repo, &all, &[name(2)]);
        let branch_cost = cost_of(&repo, &branch, &[name(3)]);
        // Room for two of the three entries, so storing the third makes the oldest go.
        let mut cache = Cache::with_budget(symbols_cost + all_cost + branch_cost - 1);

        let first = Arc::new(vec![name(1)]);
        cache.put(
            &repo,
            Part::Symbols,
            Version::of(&repo, &ListingScope::All).unwrap(),
            Arc::clone(&first),
        );
        assert!(Arc::ptr_eq(
            &cache
                .get(
                    &repo,
                    &Part::Symbols,
                    &Version::of(&repo, &ListingScope::All).unwrap()
                )
                .expect("the listing just stored"),
            &first
        ));

        // A second and a third listing: the budget holds two, so the oldest goes.
        let version = Version::of(&repo, &ListingScope::All).unwrap();
        cache.put(
            &repo,
            Part::Scope(ListingScope::All),
            version.clone(),
            Arc::new(vec![name(2)]),
        );
        cache.put(
            &repo,
            Part::Scope(ListingScope::Branch("main".into())),
            version.clone(),
            Arc::new(vec![name(3)]),
        );
        assert!(
            cache.get(&repo, &Part::Symbols, &version).is_none(),
            "the oldest listing was kept although the budget was full"
        );
        assert!(cache.bytes <= cache.budget);

        // An entry costs what it holds besides its names too: a listing of no names is
        // charged, so a server that has answered for many branches cannot keep an unbounded
        // number of them within one budget.
        assert!(
            cost_of(&repo, &branch, &[]) > std::mem::size_of::<Vec<String>>(),
            "an empty listing was charged its names only"
        );

        // A listing larger than the whole budget is not kept: the bound is not a
        // suggestion, whatever the other end's repository holds.
        let mut over = Cache::with_budget(symbols_cost);
        let big = Arc::new(vec![name(1), name(2)]);
        over.put(&repo, Part::Symbols, version.clone(), big);
        assert!(over.get(&repo, &Part::Symbols, &version).is_none());
        assert_eq!(over.bytes, 0);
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
            !Arc::ptr_eq(&before.symbols, &after.symbols),
            "a listing was answered from a version that does not describe the records"
        );
    }

    /// A listing computed while a pass is changing the record set is answered from a
    /// fresh walk and not kept: the pass records one change for all the records it moves,
    /// so an answer from the middle of it describes a record set that is neither the one
    /// before the pass nor the one after it. A transfer that re-reads a listing because a
    /// name it named is gone depends on that read not being served the same answer again.
    #[test]
    fn a_listing_computed_while_a_pass_runs_is_not_kept() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.intern("a name").unwrap();

        // A settled record set: the second answer is the first one, not another walk.
        let settled = repo.all_record_listing().unwrap();
        let settled_again = repo.all_record_listing().unwrap();
        assert!(
            Arc::ptr_eq(&settled.scope, &settled_again.scope),
            "a settled listing was not kept"
        );

        // The window a collection pass spends removing records: an operation that has
        // recorded its one change and is still moving records.
        let pass = records::Operation::new(repo.dir());
        pass.open();
        pass.writing(|| Ok(())).unwrap();
        let during = repo.all_record_listing().unwrap();
        let during_again = repo.all_record_listing().unwrap();
        assert!(
            !Arc::ptr_eq(&during.scope, &during_again.scope),
            "a listing of a record set a pass is moving was kept"
        );
        assert!(
            !Arc::ptr_eq(&during.symbols, &during_again.symbols),
            "the symbol part of a listing a pass is moving was kept"
        );
        pass.close();

        // Settled again: kept once more, so the guard is about the pass and not about
        // the cache having stopped working.
        let after = repo.all_record_listing().unwrap();
        let after_again = repo.all_record_listing().unwrap();
        assert!(
            Arc::ptr_eq(&after.scope, &after_again.scope),
            "a settled listing was not kept after a pass ended"
        );
    }

    /// A cursor names a place in the listing, and a page starts at that place: what a
    /// listing hands a page after a cursor is what follows that cursor in the listing's
    /// order - at every place, including none, the front, a name, and a name between the
    /// part of the scope and the part of the symbols.
    #[test]
    fn a_page_starts_where_its_cursor_is() {
        let temp = TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        repo.intern("a symbol").unwrap();
        repo.intern("another symbol").unwrap();
        let listing = repo.all_record_listing().unwrap();
        let names: Vec<&str> = listing.iter().collect();
        assert!(
            names.len() > 2,
            "the listing has no room for a cursor in the middle"
        );

        let mut cursors = vec![None, Some(String::new()), Some("commits/".to_owned())];
        cursors.extend(names.iter().map(|name| Some((*name).to_owned())));
        cursors.push(Some("commits/\u{7f}".to_owned()));
        for cursor in cursors {
            let after: Vec<&str> = listing.iter_after(cursor.as_deref()).collect();
            let expected: Vec<&str> = names
                .iter()
                .copied()
                .filter(|name| match cursor.as_deref() {
                    None => true,
                    Some(cursor) => *name > cursor,
                })
                .collect();
            assert_eq!(
                after, expected,
                "a page did not start where its cursor {cursor:?} is"
            );
        }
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
