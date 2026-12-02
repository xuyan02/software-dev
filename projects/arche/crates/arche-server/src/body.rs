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
/// actually kept: a body is read only after its declared length has been counted here,
/// and the count goes back down when the request is answered. A peer that finds the
/// process full is answered `503` and can try again; nothing is truncated and nothing
/// is queued.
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

    /// Count `bytes` of body against the budget, or answer `None` when the process is
    /// already holding its share.
    ///
    /// The count may pass the limit for an instant - two requests counting at once -
    /// and is put back before the request is refused, exactly like [`Connections`].
    pub(crate) fn reserve(self: &Arc<Self>, bytes: usize) -> Option<BodyReservation> {
        let charged = self.charged.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if charged > MAX_IN_FLIGHT_BODIES {
            self.charged.fetch_sub(bytes, Ordering::AcqRel);
            return None;
        }
        Some(BodyReservation {
            budget: Arc::clone(self),
            bytes,
        })
    }
}

/// One body the process has room for; dropping it gives the room back.
pub(crate) struct BodyReservation {
    budget: Arc<BodyBudget>,
    bytes: usize,
}

impl Drop for BodyReservation {
    fn drop(&mut self) {
        self.budget.charged.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
