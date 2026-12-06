//! What a server is configured with.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use arche_core::protocol::validate_branch_name;

/// How many connections one server serves at the same time.
///
/// Every connection is a thread that may wait on the other end, and the number of them is
/// the concurrency - and the memory - handed to whoever connects: without a bound, a peer
/// that opens connections and sends nothing (or half a header) holds one thread and one
/// buffer per connection until it closes them, and a few thousand of those reach the fd
/// limit, after which no request at all is accepted. `MAX_PUSH_SESSIONS` bounds what one
/// client can leave behind in a staging area; this bounds what it can hold of the process
/// itself. The default is what `arche serve` gives one root; an embedder sets its own
/// ([`ServerOptions::max_connections`]). It has no zero value: a limit that refuses every
/// connection would look like a busy server rather than a configured one, so
/// [`ServerOptions::validate`] refuses it next to the timeouts.
pub(crate) const MAX_CONNECTIONS: usize = 128;

/// How long one read or write on a connection may wait, by default.
///
/// `MAX_REQUEST_HEADERS` and the [`crate::body::Body`] limits bound how much a
/// connection may send, not how long it may take: a peer that sends one byte a minute
/// holds a thread and a buffer for ever without exceeding either. The timeout is per
/// operation, so a slow but moving transfer is not cut; a peer that stops moving gives
/// its thread back. The body of a push arrives in one request, so what one read waits
/// for is one chunk of it. It is the connection's own bound and the one an answer gets
/// when the request it answers has already used up its time ([`REQUEST_TIMEOUT`]).
///
/// It has no zero value: a zero wait cannot be set on a socket, so
/// [`ServerOptions::validate`] refuses it rather than starting a server whose every
/// request fails.
pub(crate) const CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one request may take, by default, counted from its first byte to its last.
///
/// Per-operation timeouts do not bound a request: a peer that sends one byte inside
/// each window keeps a thread - and the share of the process's body budget its request
/// counts - for as long as it likes, which is how two peers turn "no room right now"
/// into "no room for the next peer, ever". The bound that ends such a request is the
/// whole of it: the head, the body and the answer to it have this long together, and what
/// is left of it also caps each read and each write. The answer is part of that bound and
/// not a thing of its own size: a peer that reads a few bytes inside each window would
/// otherwise decide how long serving it takes, and with `MAX_CONNECTIONS` peers doing so
/// the server would be out of slots for ever without a single request exceeding a limit.
///
/// The default is generous on purpose: it is the time a push of the largest bundle a
/// request may declare (`MAX_BUNDLE_BODY`, 128 MiB) needs over a slow link - about
/// 4 minutes at 500 KiB/s - because cutting a real transfer is worse than waiting out a
/// peer that is merely slow. A peer that declares a body and does not send it waits
/// against this number and nothing else.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Directory containing Arche repositories.
    pub root: PathBuf,
    /// HTTP listen address.
    pub listen: String,
    /// Optional bearer token for every HTTP request.
    pub token: Option<String>,
    /// The second credential: the token that may move a protected branch, and a credential for
    /// everything else as well.
    ///
    /// A request that bears it is served whether or not it also bears [`Self::token`], and it is
    /// what decides that a push may move a branch of [`Self::protected`]
    /// (`crate::http::ServeContext::admin`). What it does *not* do is protect the server on its
    /// own: when `token` is `None` every request is served anyway, so a server with an
    /// `admin_token` and no `token` is open to everyone, and the admin token then constrains only
    /// which pushes may move a protected branch. With both set, a client may send either - the
    /// admin token is accepted where `token` is expected.
    pub admin_token: Option<String>,
    /// Branch names that only the admin token may update.
    pub protected: Vec<String>,
    /// How many connections the server serves at the same time
    /// (`MAX_CONNECTIONS`); a connection offered over this is answered with `503`
    /// and closed.
    ///
    /// It has no zero value either: a limit of zero serves nothing, so the server would
    /// start, accept and refuse every connection with a text that blames the peer ("too
    /// many connections"), and [`ServerOptions::validate`] refuses it instead.
    pub max_connections: usize,
    /// How long one read or write on a connection may wait before the server gives the
    /// connection up (`CONNECTION_TIMEOUT`); zero is refused by
    /// [`ServerOptions::validate`], because the socket refuses a zero wait and every
    /// request would fail.
    pub io_timeout: Duration,
    /// How long one whole request may take - its head and its body, and the answer it is
    /// given - before the server gives the connection up (`REQUEST_TIMEOUT`); zero is
    /// refused by [`ServerOptions::validate`], because a request with no time at all can
    /// never be served.
    pub request_timeout: Duration,
}

impl ServerOptions {
    /// A server with the defaults: `127.0.0.1:7700`, no tokens, `main` protected, and the default
    /// connection and timeout bounds (`MAX_CONNECTIONS`, `CONNECTION_TIMEOUT`,
    /// `REQUEST_TIMEOUT`).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            listen: "127.0.0.1:7700".to_string(),
            token: None,
            admin_token: None,
            protected: vec!["main".to_owned()],
            max_connections: MAX_CONNECTIONS,
            io_timeout: CONNECTION_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    /// Set the address the HTTP transport listens on.
    pub fn listen(mut self, listen: impl Into<String>) -> Self {
        self.listen = listen.into();
        self
    }

    /// Set the bearer token every HTTP request must carry; `None` serves every request.
    ///
    /// It is the first of the two credentials, and the second ([`Self::admin_token`]) is accepted
    /// here as well.
    pub fn token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }

    /// Set the second credential: the token that may move a protected branch, and one that is
    /// accepted for every other request too ([`Self::admin_token`] the field says what a server
    /// with an admin token and no [`Self::token`] is).
    pub fn admin_token(mut self, token: Option<String>) -> Self {
        self.admin_token = token;
        self
    }

    /// **Replace** the set of branches only the admin may move: the default `main` is not kept
    /// unless it is in `branches`, and an empty set protects nothing. [`ServerOptions::validate`]
    /// refuses a name that is not a branch name, and [`ServerOptions::protected_line`] is what
    /// says the set that took effect.
    pub fn protected(mut self, branches: Vec<String>) -> Self {
        self.protected = branches;
        self
    }

    /// Set how many connections the server serves at the same time.
    pub fn max_connections(mut self, max: usize) -> Self {
        self.max_connections = max;
        self
    }

    /// Set how long one read or write on a connection may wait.
    pub fn io_timeout(mut self, timeout: Duration) -> Self {
        self.io_timeout = timeout;
        self
    }

    /// Set how long one whole request may take - its head and its body, and the answer it
    /// is given.
    pub fn request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Refuse a policy that cannot be applied as written.
    ///
    /// The branch rule compares branch names, so a protected value that is not a branch
    /// name can never match one: it would protect nothing while looking like it did. That
    /// is the same rule the tokens follow here (`--token` with `--stdio`, `--admin` with
    /// HTTP): an option whose value cannot take effect is refused rather than dropped.
    /// An empty set is a policy of its own - nothing is protected - and it is left to
    /// [`ServerOptions::protected_line`] to say so out loud.
    ///
    /// The two timeouts are refused at zero for the same reason, and so is the connection
    /// limit. A zero wait cannot be set on a socket (`set_read_timeout` /
    /// `set_write_timeout` answer `InvalidInput`), and a request given no time at all can
    /// never be served: the server would still start, still accept, and fail every request
    /// with an error that blames the request rather than the configuration. Zero is not a
    /// way of saying "no limit" here - the timeouts are what keeps a peer from holding a
    /// thread, a connection slot and its share of the body budget for as long as it likes,
    /// so a value that turns them off is not one this server has. `max_connections == 0`
    /// has the same shape: every connection would be refused with `503 too many
    /// connections`, which reads as a busy server rather than as a server that was told to
    /// serve nobody, and "0 means unlimited" is the other reading it could be taken as.
    /// Neither reading is one this server has, so the value is refused where it is set.
    pub fn validate(&self) -> Result<()> {
        for branch in &self.protected {
            validate_branch_name(branch)
                .with_context(|| format!("invalid protected branch name {branch:?}"))?;
        }
        if self.max_connections == 0 {
            bail!(
                "max_connections must be at least one: a server with no connections serves nothing, and every peer would be refused as if the server were busy"
            );
        }
        if self.io_timeout.is_zero() {
            bail!(
                "io_timeout must be longer than zero: a zero wait on a read or a write is refused by the socket"
            );
        }
        if self.request_timeout.is_zero() {
            bail!(
                "request_timeout must be longer than zero: a request given no time can never be served"
            );
        }
        Ok(())
    }

    /// The protected branches as one line, for the startup output.
    ///
    /// The set that took effect is a fact about the running server, not something its
    /// operator should have to infer from which flags were passed: `--protect` replaces
    /// the default (`main`) instead of adding to it, so the only way to know what is
    /// protected is to have the server say it.
    pub fn protected_line(&self) -> String {
        if self.protected.is_empty() {
            "none".to_string()
        } else {
            self.protected.join(", ")
        }
    }
}

/// The tests of the rule this module states: they run the module through the same
/// entry points its callers use, so a change to this rule fails here and nowhere else.
#[cfg(test)]
mod tests {
    use crate::options::ServerOptions;
    use std::net::TcpListener;
    use std::time::Duration;
    use tempfile::TempDir;

    /// The branch rule is a policy that has to be readable back, and one that cannot be
    /// mistyped into silence: a protected value that is not a branch name matches no
    /// branch and would protect nothing, so it is refused when the server starts instead
    /// of being carried along. What did take effect is what the startup line names -
    /// including the empty set (only a library caller can ask for it), which is a policy
    /// too and is named as such rather than looking like a default.
    #[test]
    fn a_protected_branch_rule_is_validated_and_named() {
        let default = ServerOptions::new("root");
        default.validate().unwrap();
        assert_eq!(default.protected_line(), "main");

        let misspelt = ServerOptions::new("root").protected(vec!["release branch".to_owned()]);
        let error = format!("{:#}", misspelt.validate().unwrap_err());
        assert!(
            error.contains("invalid protected branch name"),
            "a name that can never match a branch was accepted: {error}"
        );

        // `--protect release` protects `release` and no longer `main`: the set is the
        // flags', not the flags plus the default, and this is the value the server says.
        let replaced = ServerOptions::new("root").protected(vec!["release".to_owned()]);
        assert_eq!(replaced.protected_line(), "release");

        let nothing = ServerOptions::new("root").protected(Vec::new());
        nothing.validate().unwrap();
        assert_eq!(nothing.protected_line(), "none");
    }
    /// A zero timeout is not "no limit", it is a server that fails every request: the socket
    /// refuses a zero wait (`set_read_timeout` / `set_write_timeout` answer `InvalidInput`, so
    /// the head is never read and even the `400` cannot be written), and a request given no
    /// time at all runs out before its first byte is read. Neither value can take effect, so
    /// both are refused where the protected names are refused - when the server starts, with
    /// an error naming the option, instead of on every request with one blaming the request.
    #[test]
    fn a_timeout_that_cannot_take_effect_is_refused() {
        ServerOptions::new("root").validate().unwrap();

        let no_io_wait = ServerOptions::new("root").io_timeout(Duration::ZERO);
        let error = format!("{:#}", no_io_wait.validate().unwrap_err());
        assert!(
            error.contains("io_timeout"),
            "a zero wait on a read or a write was accepted: {error}"
        );

        let no_request_time = ServerOptions::new("root").request_timeout(Duration::ZERO);
        let error = format!("{:#}", no_request_time.validate().unwrap_err());
        assert!(
            error.contains("request_timeout"),
            "a request given no time at all was accepted: {error}"
        );

        // The startup path asks the same question, so the refusal happens before the listening
        // line is printed and before the first `accept`: a server that cannot serve a single
        // request is not one that starts and then blames each request for it.
        let temp = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let error = format!(
            "{:#}",
            crate::http::serve_with_listener(
                &ServerOptions::new(temp.path()).io_timeout(Duration::ZERO),
                listener,
            )
            .unwrap_err()
        );
        assert!(
            error.contains("io_timeout"),
            "a server with a zero io_timeout started anyway: {error}"
        );
    }
    /// A connection limit of zero is the same kind of value as a zero timeout: it is not a
    /// policy ("no limit", which some configuration conventions read `0` as) but a server that
    /// serves nothing. `Connections::enter` refuses every connection at `0`, so the server
    /// would print its listening line, accept, and answer every peer `503 too many
    /// connections` - a text that blames the server's load and not the value that was set.
    /// It is refused where it is configured, naming the option, before the loop starts.
    #[test]
    fn a_connection_limit_that_serves_nothing_is_refused() {
        let no_connections = ServerOptions::new("root").max_connections(0);
        let error = format!("{:#}", no_connections.validate().unwrap_err());
        assert!(
            error.contains("max_connections"),
            "a limit of zero connections was accepted: {error}"
        );

        // One is the smallest limit that serves something, and it stays accepted.
        ServerOptions::new("root")
            .max_connections(1)
            .validate()
            .unwrap();

        let temp = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let error = format!(
            "{:#}",
            crate::http::serve_with_listener(
                &ServerOptions::new(temp.path()).max_connections(0),
                listener,
            )
            .unwrap_err()
        );
        assert!(
            error.contains("max_connections"),
            "a server with a connection limit of zero started anyway: {error}"
        );
    }
}
