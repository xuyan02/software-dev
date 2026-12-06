//! The bodies a request may carry and an answer may be, and what the process holds of them.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};

/// The body of one request, as the bytes that came after the head.
///
/// The head and the body arrive together, so the body is already in the buffer the head
/// was read into: it is that buffer, not a copy of its tail. Copying it out - which is
/// what this used to do - gave every request a second allocation of its own size, and a
/// push has no use for one: the bytes are read where they are (decoded as a bundle, or
/// staged record by record) and nothing takes them over as an owned value.
pub(crate) struct RequestBody {
    pub(crate) bytes: Vec<u8>,
}

impl RequestBody {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// The body of a request as text, for the requests that carry lines rather than records.
///
/// A body that is not UTF-8 is the request's own mistake, and it is the same mistake on
/// either transport: the ref lines of a push are text wherever they arrive, so the rule is
/// asked here and not once per transport ([`crate::routes`] reads them).
pub(crate) fn text(body: &[u8]) -> Result<&str> {
    std::str::from_utf8(body).context("request body is not UTF-8")
}

/// What one request body carries, which decides how much it may declare.
///
/// A body is read into memory before it is routed, and its length is the client's
/// statement: without a cap one request could ask the server - and Foundry, which
/// embeds it - to hold as much as it likes. The cap is per kind, because the kinds
/// differ by orders of magnitude and one number for all of them lets the smallest
/// thing a client sends claim what the largest is allowed: a push carries a
/// repository's worth of records in one body, a record write carries one record, and a
/// ref update carries a few hundred bytes per branch.
///
/// These bound one request. What the process holds at once is bounded as well, and not
/// by their product with [`crate::options::MAX_CONNECTIONS`] - that would be
/// `128 × 128 MiB ≈ 16 GiB` for bundles alone: see [`MAX_IN_FLIGHT_BODIES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Body {
    /// One push: a whole bundle of records, or the ref lines of a push whose records
    /// arrived one at a time.
    Bundle,
    /// One record set, uploaded as a pack of its own rather than inside a bundle: a push
    /// that carries its records one at a time sends the pack it prepared this way
    /// ([`Body::of_a_record_write`], design.md §12.8).
    Pack,
    /// One record, staged for a push that is completed by a later request.
    Record,
    /// One comment store, exported or imported whole.
    Comments,
}

impl Body {
    /// The most this kind of body may declare.
    pub(crate) fn limit(self) -> usize {
        match self {
            Self::Bundle => MAX_BUNDLE_BODY,
            // A pack is one record set, which is what a bundle carries as well: see
            // [`Self::of_a_record_write`].
            Self::Pack => MAX_BUNDLE_BODY,
            Self::Record => MAX_RECORD_BODY,
            Self::Comments => MAX_COMMENTS_BODY,
        }
    }

    /// The request line's path, as a repository-relative one: what follows
    /// `/<repository>/`.
    ///
    /// This is the split the routing and the bound share. Two implementations of it drift:
    /// `strip_prefix("files/")` and `trim_start_matches("files/")` read
    /// `files/files/packs/<hex>.pack` as two different requests, so the route judged it a pack
    /// write while the bound judged it a record write.
    pub(crate) fn relative(path: &str) -> &str {
        let path = path.split('?').next().unwrap_or(path);
        path.trim_start_matches('/')
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or("")
    }

    /// What a write of `<relative>` carries, when it is a write of a record at
    /// `files/<what follows>`.
    pub(crate) fn record_write(relative: &str) -> Option<&str> {
        relative.strip_prefix("files/")
    }

    /// What the request line says this body is.
    ///
    /// The limit is chosen by what the request asks to do, never by what the peer
    /// declares: a request that carries a record cannot borrow a bundle's budget by
    /// sending more bytes. Anything the server does not route to a write is read under
    /// the smallest bound and answered like any unknown path.
    pub(crate) fn of(method: &str, path: &str) -> Self {
        let relative = Self::relative(path);
        match (method, relative) {
            ("POST", "push") | ("PUT", "refs") => Self::Bundle,
            ("PUT", "comments") => Self::Comments,
            ("PUT", relative) => match Self::record_write(relative) {
                Some(relative) => Self::of_a_record_write(relative),
                None => Self::Record,
            },
            _ => Self::Record,
        }
    }

    /// What a write of `files/<relative>` carries, which is what decides its bound.
    ///
    /// Most of what a push stages is one record: an object, a symbol or a commit is read,
    /// checked against the hash it is named by, and moved, so one file's worth of bytes is
    /// the whole of it ([`MAX_RECORD_BODY`]) - and the line a client writes such a record
    /// with is the same on both transports, so both ask this.
    ///
    /// A pack is not one of them: it is one record set, the same thing a bundle carries as a
    /// pack record, so the bytes uploaded here are a repository's worth and not a file's
    /// ([`MAX_BUNDLE_BODY`]). Both ways of bringing the records of one push are then bounded
    /// by one number - design.md §12.8 names them as the two ways to send a pack - and a
    /// repository whose packs grew past a single record's bound can still be pushed to by a
    /// client that uploads its records one at a time.
    pub(crate) fn of_a_record_write(relative: &str) -> Self {
        match relative.strip_prefix("packs/") {
            Some(name) if !name.contains('/') && name.ends_with(".pack") => Self::Pack,
            _ => Self::Record,
        }
    }
}

/// Most a whole push may declare: the records of one bundle, or the ref lines that
/// publish records uploaded one at a time. A pack a push uploads on its own is a record set
/// as well and is bounded by this same number ([`Body::of_a_record_write`]).
pub(crate) const MAX_BUNDLE_BODY: usize = 128 * 1024 * 1024;

/// Most one record may declare. A record is one object, symbol or commit: it is
/// read, checked against the hash it is named by, and moved, so it is one file's worth
/// of bytes and not a repository's.
pub(crate) const MAX_RECORD_BODY: usize = 32 * 1024 * 1024;

/// Most one comment store may declare. The store is a table that travels whole, so its
/// bound is a table's worth - larger than a record, smaller than a push.
pub(crate) const MAX_COMMENTS_BODY: usize = 64 * 1024 * 1024;

/// How much request body this process holds at once.
///
/// [`crate::options::MAX_CONNECTIONS`] bounds how many peers are served at the same time, and the
/// [`Body`] limits bound what one request may declare - but their product is what the
/// process would hold if both bounds were reached: 128 connections each sending a
/// maximum bundle is about 16 GiB, and allocation failure in Rust aborts the process,
/// which for Foundry is the process running everything else. This is the bound that is
/// actually kept: the body of a request is counted here as it arrives, and the count
/// goes back down when the request is answered. A peer that finds the process full is
/// answered `503` and can try again; nothing is truncated and nothing is queued.
///
/// What is counted is the bytes that are here, not the bytes the peer said it would
/// send: the count is a statement about what the process holds, and a peer that
/// declares a body and then sends it slowly would otherwise hold a share of this budget
/// without holding a byte of it - two such peers could take the whole budget and every
/// push would be answered `503` for as long as they liked. Counting as the body arrives
/// makes a request's share what it is actually holding; how long it may hold it is
/// bounded by the request's own deadline ([`crate::http::Deadline`]).
pub(crate) const MAX_IN_FLIGHT_BODIES: usize = 2 * MAX_BUNDLE_BODY;

/// Most one answer may carry.
///
/// An answer is what a repository holds, not what a request asks for: a record is one object,
/// symbol or commit, and it can be a pack - a record set, which is the size of the repository
/// that holds it ([`crate::routes::Answer::Body`], [`crate::answers::record_answer`]). What
/// bounds one answer is what a client can read of it: this is the number the client's own
/// transport refuses a declared body past, because one push bundle is the largest thing the
/// two sides exchange - so an answer larger than it is one no `arche` client takes, and
/// holding it would spend the process's memory on bytes whose only reader hangs up.
pub(crate) const MAX_ANSWER_BODY: usize = MAX_BUNDLE_BODY;

/// How much answer this process holds at once.
///
/// The bytes of an answer are held from the moment they are read to the moment the peer has
/// read them, and a peer decides how long that is ([`crate::http::Deadline`] bounds it).
/// [`MAX_ANSWER_BODY`] bounds one answer, and [`crate::options::MAX_CONNECTIONS`] bounds how
/// many answers are being written at once - their product is what the process would hold if
/// only the first bound existed, which is the same 16 GiB that [`MAX_IN_FLIGHT_BODIES`] exists
/// for, on the side a request does not have to send anything to reach. So an answer is counted
/// here as it is read or built, and the count goes back down when it has been written; a
/// request that finds the process full of answers is answered `503` and can be sent again.
pub(crate) const MAX_IN_FLIGHT_ANSWERS: usize = 2 * MAX_ANSWER_BODY;

/// Bytes the process holds against one bound.
///
/// The two things a request brings and takes are counted with this, and they are counted the
/// same way: what a request's body holds is bounded by [`MAX_IN_FLIGHT_BODIES`], what the
/// answers being written hold by [`MAX_IN_FLIGHT_ANSWERS`], and what is counted is the bytes
/// that are here at the moment of counting rather than a declared length
/// ([`HeldBytesCount::count`]).
pub(crate) struct HeldBytes {
    limit: usize,
    charged: AtomicUsize,
}

impl HeldBytes {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            charged: AtomicUsize::new(0),
        }
    }

    /// The count of one request's body or one answer, which starts at nothing and grows as
    /// the bytes arrive ([`HeldBytesCount::count`]).
    pub(crate) fn watch(self: &Arc<Self>) -> HeldBytesCount {
        HeldBytesCount {
            held: Arc::clone(self),
            bytes: 0,
        }
    }
}

/// One body or one answer as the process holds it; dropping it gives the room back.
pub(crate) struct HeldBytesCount {
    held: Arc<HeldBytes>,
    bytes: usize,
}

impl HeldBytesCount {
    /// Count `bytes` more, or answer `false` when the process has no room - in which case
    /// nothing was counted and the bytes so far are given back when this is dropped.
    ///
    /// The count may pass the limit for an instant - two requests counting at once - and is
    /// put back before the request is refused, exactly like [`crate::http::Connections`].
    pub(crate) fn count(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let charged = self.held.charged.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if charged > self.held.limit {
            self.held.charged.fetch_sub(bytes, Ordering::AcqRel);
            return false;
        }
        self.bytes += bytes;
        true
    }

    /// Give back `bytes` of what was counted - an upper bound that turned out to be larger
    /// than what the answer holds.
    ///
    /// A count that is taken before the bytes exist (a comment store merged from the two
    /// tables it may hold) is an estimate, and the room the process sees has to be the bytes
    /// that travel and not the estimate they were counted at. Giving back more than is held
    /// gives back what is held: a count never becomes negative, and no caller can hand the
    /// budget room it never took.
    pub(crate) fn give_back(&mut self, bytes: usize) {
        let given = bytes.min(self.bytes);
        self.held.charged.fetch_sub(given, Ordering::AcqRel);
        self.bytes -= given;
    }
}

impl Drop for HeldBytesCount {
    fn drop(&mut self) {
        self.held.charged.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// The body of one answer, and the room it takes of [`MAX_IN_FLIGHT_ANSWERS`] until it has
/// been written.
///
/// An answer is not a request: it is built here and read by the peer, so what it holds is
/// held until the last byte of it has gone out. Carrying the count with the bytes is what
/// makes that one lifetime - the room is given back when the answer is dropped, not when the
/// route that answered returns - and what a transport writes is [`Self::as_bytes`].
pub(crate) struct AnswerBody {
    bytes: Vec<u8>,
    /// The room this answer was counted against, when it had to be counted: the bytes of an
    /// answer the rule that built it already bounds (a listing page, an error line) are not
    /// one the process needs room for. Held for as long as the bytes are, and given back when
    /// they are dropped ([`HeldBytesCount`]).
    _held: Option<HeldBytesCount>,
}

impl AnswerBody {
    /// An answer the rule that built it already bounds.
    ///
    /// A listing page carries `arche_core::protocol::LISTING_PAGE_BYTES` of names at most, a
    /// refusal is one line, and a `GET source` is a repository's config: what such an answer
    /// holds is a bound of its own, so it is not counted against the room the answers that
    /// belong to the repository are counted against.
    pub(crate) fn bounded(bytes: Vec<u8>) -> Self {
        Self { bytes, _held: None }
    }

    /// An answer counted against the room it was read or built under
    /// ([`HeldBytesCount`]).
    pub(crate) fn held(bytes: Vec<u8>, held: HeldBytesCount) -> Self {
        Self {
            bytes,
            _held: Some(held),
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the budget holds is what a request counted, and the whole of it is given
    /// back when the request ends: a peer that stops sending mid-body does not leave its
    /// share of the process behind.
    #[test]
    fn a_count_is_given_back_when_the_request_ends() {
        let budget = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_BODIES));
        {
            let mut first = budget.watch();
            assert!(first.count(1024));
            assert!(first.count(1024));
        }
        let mut second = budget.watch();
        assert!(
            second.count(MAX_IN_FLIGHT_BODIES),
            "the count was not returned"
        );
        assert!(!second.count(1), "the budget handed out more than it holds");
    }

    /// An upper bound that was counted before the bytes existed is narrowed to what the
    /// answer actually holds: the room the process sees is what it holds, and giving back
    /// more than was counted gives back only what was taken.
    #[test]
    fn a_count_can_be_narrowed_to_the_bytes_that_travel() {
        let budget = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_BODIES));
        {
            let mut held = budget.watch();
            assert!(held.count(1024));
            held.give_back(1024 - 100);
            // Only 100 bytes are held: the rest of the budget is the room everything else
            // has, in this request and every other.
            let mut rest = budget.watch();
            assert!(rest.count(MAX_IN_FLIGHT_BODIES - 100));
        }
        // Nothing of either count is left when the counts are dropped.
        {
            let mut whole_again = budget.watch();
            assert!(whole_again.count(MAX_IN_FLIGHT_BODIES));
        }

        // Giving back more than is held gives back what is held.
        let mut held = budget.watch();
        assert!(held.count(64));
        held.give_back(usize::MAX);
        let mut rest = budget.watch();
        assert!(rest.count(MAX_IN_FLIGHT_BODIES));
    }

    /// A write of a pack and a bundle carry the same thing - one record set - so they declare
    /// under the same bound, while a record write declares what one record is worth. The judgement
    /// is the relative path's, not the method's, and both transports ask it
    /// ([`Body::of_a_record_write`]).
    #[test]
    fn a_pack_write_declares_a_record_set_and_a_record_write_one_record() {
        let pack = "packs/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.pack";
        assert_eq!(Body::of("PUT", &format!("/repo/files/{pack}")), Body::Pack);
        assert_eq!(
            Body::of("PUT", &format!("/repo/files/{pack}")).limit(),
            MAX_BUNDLE_BODY,
            "a pack was bounded by what one record is worth"
        );
        assert_eq!(
            Body::of_a_record_write(pack).limit(),
            MAX_BUNDLE_BODY,
            "the stdio write of a pack declared less than the HTTP one"
        );
        let record =
            "objects/01/23/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            Body::of("PUT", &format!("/repo/files/{record}")),
            Body::Record
        );
        assert_eq!(
            Body::of_a_record_write(record).limit(),
            MAX_RECORD_BODY,
            "one record was bounded by what a record set is worth"
        );
        // Nothing that is not a pack file gets a record set's bound: a name that only looks like
        // one is a record write, and is read as the smallest body there is.
        assert_eq!(Body::of_a_record_write("packs/notes.txt"), Body::Record);
        assert_eq!(Body::of_a_record_write("packs/a/b.pack"), Body::Record);
    }

    /// A declared length is not a byte: a request that has not read anything holds
    /// nothing, so the peers that declared the largest body there is leave the whole
    /// budget to the requests that do send one.
    #[test]
    fn a_request_that_has_read_nothing_holds_nothing() {
        let budget = Arc::new(HeldBytes::new(MAX_IN_FLIGHT_BODIES));
        let mut declared = vec![budget.watch(), budget.watch(), budget.watch()];
        for reservation in &mut declared {
            assert!(reservation.count(0));
        }
        let mut arriving = budget.watch();
        assert!(arriving.count(MAX_BUNDLE_BODY));
        assert!(
            arriving.count(MAX_BUNDLE_BODY),
            "the declared requests took a share of the budget"
        );
        assert!(!arriving.count(1), "the limit was not kept");
    }
}
