//! The bodies a request may carry, and what the process holds of them.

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

    /// The body as text, for the requests that carry lines rather than records.
    pub(crate) fn as_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.bytes).context("request body is not UTF-8")
    }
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
/// by their product with [`MAX_CONNECTIONS`] - that would be `128 × 128 MiB ≈ 16 GiB`
/// for bundles alone: see [`MAX_IN_FLIGHT_BODIES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Body {
    /// One push: a whole bundle of records, or the ref lines of a push whose records
    /// arrived one at a time.
    Bundle,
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
            Self::Record => MAX_RECORD_BODY,
            Self::Comments => MAX_COMMENTS_BODY,
        }
    }

    /// What the request line says this body is.
    ///
    /// The limit is chosen by what the request asks to do, never by what the peer
    /// declares: a request that carries a record cannot borrow a bundle's budget by
    /// sending more bytes. Anything the server does not route to a write is read under
    /// the smallest bound and answered like any unknown path.
    pub(crate) fn of(method: &str, path: &str) -> Self {
        let path = path.split('?').next().unwrap_or(path);
        let relative = path
            .trim_start_matches('/')
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or("");
        match (method, relative) {
            ("POST", "push") | ("PUT", "refs") => Self::Bundle,
            ("PUT", "comments") => Self::Comments,
            _ => Self::Record,
        }
    }
}

/// Most a whole push may declare: the records of one bundle, or the ref lines that
/// publish records uploaded one at a time.
pub(crate) const MAX_BUNDLE_BODY: usize = 128 * 1024 * 1024;

/// Most one record may declare. A record is one object, symbol, commit or pack: it is
/// read, checked against the hash it is named by, and moved, so it is one file's worth
/// of bytes and not a repository's.
pub(crate) const MAX_RECORD_BODY: usize = 32 * 1024 * 1024;

/// Most one comment store may declare. The store is a table that travels whole, so its
/// bound is a table's worth - larger than a record, smaller than a push.
pub(crate) const MAX_COMMENTS_BODY: usize = 64 * 1024 * 1024;

/// How much request body this process holds at once.
///
/// [`MAX_CONNECTIONS`] bounds how many peers are served at the same time, and the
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

/// How much body the requests being read right now are charged against
/// [`MAX_IN_FLIGHT_BODIES`].
pub(crate) struct BodyBudget {
    charged: AtomicUsize,
}

impl BodyBudget {
    pub(crate) fn new() -> Self {
        Self {
            charged: AtomicUsize::new(0),
        }
    }

    /// The count of one request's body, which starts at nothing and grows as the body
    /// arrives ([`BodyReservation::count`]).
    pub(crate) fn watch(self: &Arc<Self>) -> BodyReservation {
        BodyReservation {
            budget: Arc::clone(self),
            bytes: 0,
        }
    }
}

/// One body as the process holds it; dropping it gives the room back.
pub(crate) struct BodyReservation {
    budget: Arc<BodyBudget>,
    bytes: usize,
}

impl BodyReservation {
    /// Count `bytes` more of body, or answer `false` when the process has no room -
    /// in which case nothing was counted and the request's bytes so far are given back
    /// when it is dropped.
    ///
    /// The count may pass the limit for an instant - two requests counting at once -
    /// and is put back before the request is refused, exactly like
    /// [`crate::http::Connections`].
    pub(crate) fn count(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let charged = self.budget.charged.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if charged > MAX_IN_FLIGHT_BODIES {
            self.budget.charged.fetch_sub(bytes, Ordering::AcqRel);
            return false;
        }
        self.bytes += bytes;
        true
    }
}

impl Drop for BodyReservation {
    fn drop(&mut self) {
        self.budget.charged.fetch_sub(self.bytes, Ordering::AcqRel);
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
        let budget = Arc::new(BodyBudget::new());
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

    /// A declared length is not a byte: a request that has not read anything holds
    /// nothing, so the peers that declared the largest body there is leave the whole
    /// budget to the requests that do send one.
    #[test]
    fn a_request_that_has_read_nothing_holds_nothing() {
        let budget = Arc::new(BodyBudget::new());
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
