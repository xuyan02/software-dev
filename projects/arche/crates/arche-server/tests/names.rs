//! Repository names, which paths name them, and what a listing leaves out.

mod common;

use common::*;

use std::fs;

use arche_core::Repository;
use tempfile::TempDir;

/// A repository name is a path segment under the serve root and one line of the list
/// `GET /repos` answers, and it comes from a query parameter: a name that is neither is
/// refused where it would become a path. An empty name or `.` is the root itself - which
/// would put a `.arche` where the server's own directories are - and a name holding a line
/// break is two repositories in a list that holds one per line.
#[test]
fn a_repository_name_that_is_not_one_path_segment_is_refused() {
    let root = TempDir::new().unwrap();
    let address = serve(&root);

    for query in [
        "name=",
        "name=.",
        "name=..",
        "name=a%0Ab",
        "name=..%2Fescape",
        "name=a%2Fb",
    ] {
        let (status, body) = request_with_body(address, "POST", &format!("/repos?{query}"), b"");
        assert_eq!(
            status,
            400,
            "POST /repos?{query} was not refused: {}",
            String::from_utf8_lossy(&body)
        );
    }
    assert!(
        !root.path().join(".arche").exists(),
        "a refused name initialised the serve root as a repository"
    );

    let (status, _) = request_with_body(address, "POST", "/repos?name=project", b"");
    assert_eq!(status, 201, "a valid name was refused");
    assert!(root.path().join("project").join(".arche").is_dir());
}

/// Creating a name that is already taken is the request's answer, not this server's failure.
///
/// `POST /repos` answers what `arche init` answers - `already exists` - for every name it
/// may not fill: a repository, a claim another initialisation is filling right now, and a
/// path that is not a directory. A `500` for that is indistinguishable from a server fault,
/// so a creation retried after a lost answer, a preparation step run twice and two peers
/// creating the same name all read the wrong thing: one says "broken", the other says
/// "busy", and neither says "this name is taken".
#[test]
fn creating_a_repository_name_that_is_taken_is_a_conflict() {
    let root = TempDir::new().unwrap();
    let address = serve(&root);

    let (status, _) = request_with_body(address, "POST", "/repos?name=project", b"");
    assert_eq!(status, 201, "a fresh name was refused");

    // The second creation is the same request as the first: the name is taken, and the
    // repository behind it is the one the first created.
    let (status, body) = request_with_body(address, "POST", "/repos?name=project", b"");
    assert_eq!(
        status,
        409,
        "creating a taken name was not answered as a conflict: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        String::from_utf8_lossy(&body).contains("already exists"),
        "the answer did not say the name is taken: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        Repository::open(root.path().join("project")).is_ok(),
        "the repository the first creation published was disturbed by the second"
    );
    // What the listing names is still one repository, and it is one a request can read.
    let (status, listing) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&listing), "project");
    let (status, _) = request_with_body(address, "GET", "/project/refs", b"");
    assert_eq!(status, 200);
}

/// A repository name in the request path is a path segment and one line of the listing, so
/// a name this server would not create is not one it addresses: the request is refused
/// before it becomes a path, and it is refused as the request's fault. A `500` there is
/// indistinguishable from a real fault - a client reads only `404` as an answer about a
/// name - so a remote configured with such a name would look like a failing server.
#[test]
fn a_repository_name_in_the_path_that_is_not_one_segment_is_refused() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let address = serve(&root);

    for path in ["/", "/.", "/../project/refs", "/a\u{1}b/refs"] {
        let (status, body) = request_with_body(address, "GET", path, b"");
        assert_eq!(
            status,
            400,
            "GET {path} was not refused as a bad request: {}",
            String::from_utf8_lossy(&body)
        );
    }
    assert!(
        !root.path().join(".arche").exists(),
        "a refused name named the serve root"
    );

    let (status, _) = request_with_body(address, "GET", "/project/refs", b"");
    assert_eq!(status, 200, "a name this server would create was refused");
}

/// The list is one name per line, so a directory under the root that does not name one
/// repository is left out of it: a name written by a version that took anything would
/// otherwise be read as two repositories, one of which does not exist, by every client that
/// walks the list.
#[test]
fn a_repository_listing_names_one_repository_per_line() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    // What an older version could have left behind: a directory whose name is two lines.
    let odd = root.path().join("first\nsecond");
    Repository::init(&odd).unwrap();
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "project",
        "the listing named a directory that is not one repository"
    );
}

/// A repository name the listing cannot spell is not a repository any request opens: the
/// first segment of a request path is decoded to UTF-8, so a directory whose name is not
/// UTF-8 cannot be named by a request at all. Naming it after replacing its bytes with
/// U+FFFD (`to_string_lossy`) would offer a repository that answers `500` to every request
/// for it - "this name is not here" dressed up as a broken server - so the listing leaves it
/// out instead.
#[cfg(unix)]
#[test]
fn a_repository_listing_leaves_out_a_name_no_request_can_spell() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    // A name a filesystem accepts and this protocol cannot carry: no percent-encoded path
    // segment decodes to it, because the decoder answers UTF-8.
    let odd = root.path().join(OsStr::from_bytes(b"caf\xe9"));
    Repository::init(&odd).unwrap();
    assert!(
        odd.join(".arche").is_dir(),
        "the repository with the odd name is not there"
    );
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "project",
        "the listing named a repository no request can address"
    );
}

/// The name a request path carries is decoded the way the `?name=` of `POST /repos` is, so
/// what one creates is what the other addresses. A space and a `?` travel as `%20` and `%3F`
/// in a path - a segment read as it stands would name the repository before the character, a
/// different repository, whose refs the request would answer - and a segment that is not
/// valid percent-encoding names no repository at all instead of some other one.
#[test]
fn a_repository_name_in_the_path_is_the_name_the_query_created() {
    let root = TempDir::new().unwrap();
    let address = serve(&root);

    for (query, path, directory) in [
        ("name=a%20b", "/a%20b/refs", "a b"),
        ("name=a%3Fb", "/a%3Fb/refs", "a?b"),
        (
            "name=%E7%94%A8%E6%88%B7",
            "/%E7%94%A8%E6%88%B7/refs",
            "用户",
        ),
    ] {
        let (status, body) = request_with_body(address, "POST", &format!("/repos?{query}"), b"");
        assert_eq!(
            status,
            201,
            "POST /repos?{query} was refused: {}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            root.path().join(directory).join(".arche").is_dir(),
            "the query created no repository named {directory:?}"
        );
        // Nothing under the root is named by a prefix of that name, so a request read as
        // the segment as it stands would be answered as a repository that is not there.
        let (status, body) = request_with_body(address, "GET", path, b"");
        assert_eq!(
            status,
            200,
            "GET {path} did not reach the repository the query created: {}",
            String::from_utf8_lossy(&body)
        );
    }

    // The listing names the repository, and it names it as a path decodes to it.
    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8(body).unwrap(), "a b\na?b\n用户");

    for path in ["/a%zzb/refs", "/a%2/refs"] {
        let (status, body) = request_with_body(address, "GET", path, b"");
        assert_eq!(
            status,
            400,
            "GET {path} was not refused as a badly encoded name: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

/// A listing offers what a request for it can read, so a directory an initialisation
/// claimed and never filled - what a killed `arche init` or `arche clone` leaves - is not
/// one of them: every request for it answers "there is no repository under this name", so a
/// client that took the name from the listing would see a repository it cannot use.
#[test]
fn a_repository_listing_leaves_out_an_initialisation_that_never_finished() {
    let root = TempDir::new().unwrap();
    Repository::init(root.path().join("project")).unwrap();
    let half = root.path().join("half");
    fs::create_dir_all(half.join(".arche")).unwrap();
    fs::write(half.join(".arche").join("init.lock"), b"").unwrap();
    let address = serve(&root);

    let (status, body) = request_with_body(address, "GET", "/repos", b"");
    assert_eq!(status, 200);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "project",
        "the listing named an initialisation that never finished"
    );

    // It is what the listing leaves out, not a repository: a request for it is answered as
    // the name it is - no repository here - which is why offering it would offer nothing a
    // client could use.
    let (status, _) = request_with_body(address, "GET", "/half/refs", b"");
    assert_eq!(status, 404);
}

/// A branch name is a query value as well as a ref segment: `&`, `=`, `#` and `%`
/// are legal in one and mean something in a URL. The name crosses the wire
/// percent-encoded and the route decodes it, so the listing is about the branch
/// that was asked for. A route that concatenated the raw text instead would answer
/// about another branch, and a `#` would turn the rest of the query - `after=`
/// included - into a fragment the server never reads.
#[test]
fn a_branch_whose_name_holds_a_query_character_is_listed_under_its_encoded_name() {
    let root = TempDir::new().unwrap();
    let repo = Repository::init(root.path().join("project")).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    let head = repo.commit_index("init", true).unwrap();
    repo.set_ref("refs/heads/a&b", head).unwrap();
    repo.set_ref("refs/heads/feat#x", head).unwrap();
    let hex = head.to_hex();
    let commit_path = format!("commits/{}/{}/{}", &hex[..2], &hex[2..4], hex);
    drop(repo);
    let address = serve(&root);

    // `%26` is `&`: this asks about the branch `a&b`.
    let (status, body) = request_with_body(address, "GET", "/project/files?branch=a%26b", b"");
    assert_eq!(status, 200, "an encoded branch name was not listed");
    assert!(
        String::from_utf8(body)
            .unwrap()
            .lines()
            .any(|line| line == commit_path),
        "the listing of a branch named a&b did not name its commit"
    );

    // `%23` is `#`: the parameters behind the name are part of the request.
    let (status, body) =
        request_with_body(address, "GET", "/project/files?branch=feat%23x&after=", b"");
    assert_eq!(
        status, 200,
        "a branch named feat#x lost the parameters that follow it"
    );
    assert!(
        String::from_utf8(body)
            .unwrap()
            .lines()
            .any(|line| line == commit_path),
        "the page of a branch named feat#x did not name its commit"
    );

    // The raw form names a different branch, which is why the name is encoded:
    // `branch=a` is not a branch here, so this is "no such branch" rather than a
    // listing of somebody else's branch.
    let (status, body) = request_with_body(address, "GET", "/project/files?branch=a&b", b"");
    assert_eq!(status, 404, "a raw `&` in the name listed some branch");
    assert_eq!(body, arche_core::protocol::BRANCH_NOT_FOUND.as_bytes());
}
