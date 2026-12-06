use super::*;

/// A record set written by an earlier version kept one lease file for all of its operations.
/// This version reads nothing from it, so opening the repository takes the name away - which
/// is the only moment a repository nobody writes to would lose it.
#[test]
fn opening_a_repository_removes_the_lease_file_an_earlier_version_shared() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let legacy = repo.dir().join("records.pass");
    fs::write(&legacy, b"").unwrap();
    drop(repo);

    let reopened = Repository::open(temp.path()).unwrap();
    assert!(
        !reopened.dir().join("records.pass").exists(),
        "the lease file an earlier version shared outlived the open"
    );
}

#[test]
fn source_fetch_uses_a_normal_git_directory() {
    let source = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(source.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Tester"]);
    fs::write(source.path().join("README.md"), "source\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "initial"]);

    let workspace = TempDir::new().unwrap();
    let repo = Repository::init(workspace.path()).unwrap();
    repo.set_source_url(source.path().to_str().unwrap())
        .unwrap();
    drop(repo);
    let repo = Repository::open(workspace.path()).unwrap();
    repo.source_fetch().unwrap();

    assert!(workspace.path().join(".git").is_dir());
    assert!(!workspace.path().join(".arche/source.git").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join("README.md")).unwrap(),
        "source\n"
    );
    let ignore = fs::read_to_string(workspace.path().join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|line| line.trim() == ".arche/"));
    assert_eq!(
        repo.source_status().unwrap().trim(),
        "",
        "the .gitignore arche wrote itself is reported as an uncommitted change"
    );
}

#[test]
fn migrates_legacy_source_cache_directory() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let old = temp.path().join(".arche/source");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        temp.path().join(".git"),
        "gitdir: .arche/source/worktrees/root\n",
    )
    .unwrap();
    drop(repo);

    Repository::open(temp.path()).unwrap();

    assert!(temp.path().join(".arche/source.git/HEAD").is_file());
    assert!(!old.exists());
    let pointer = fs::read_to_string(temp.path().join(".git")).unwrap();
    assert!(
        pointer.contains(".arche/source.git/worktrees/root"),
        "{pointer}"
    );
}

#[test]
fn create_system_updates_worktree_then_commits() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (qname, _) = repo.create_technical_system("app").unwrap();
    assert_eq!(repo.resolve(qname).unwrap(), "technical/app");
    assert!(repo.find_by_qname("technical/app").is_ok());
    assert_eq!(repo.log(None).unwrap().len(), 1);

    repo.add_all().unwrap();
    repo.commit_index("add app", false).unwrap();
    let log = repo.log(None).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].1.message, "add app");
}

/// Adding one source file stages what the file is, what it owns and what names
/// it: the file object, the design objects whose source is that path (a class
/// is named after itself, so only reading it can tell), and every list and
/// directory object on the way up. Nothing outside that set is staged - the
/// list of files, the directory of this file and the branch root are enough to
/// carry it.
#[test]
fn adding_a_file_stages_what_the_file_is_and_what_names_it() {
    let source = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(source.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Tester"]);
    fs::create_dir_all(source.path().join("src")).unwrap();
    fs::write(source.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(source.path().join("src/other.rs"), "fn other() {}\n").unwrap();
    git(&["add", "src"]);
    git(&["commit", "-q", "-m", "initial"]);

    let workspace = TempDir::new().unwrap();
    let repo = Repository::init(workspace.path()).unwrap();
    repo.set_source_url(source.path().to_str().unwrap())
        .unwrap();
    drop(repo);
    let repo = Repository::open(workspace.path()).unwrap();
    repo.source_fetch().unwrap();
    repo.source_sync().unwrap();

    let (namespace, _) = repo.create_technical_namespace("technical", "app").unwrap();
    let namespace = repo.resolve(namespace).unwrap();
    let (class, _) = repo
        .create_technical_class(None, Some(&namespace), "Runner")
        .unwrap();
    let class = repo.resolve(class).unwrap();
    repo.set_string_ref(&class, "file", "technical/file/src/main.rs")
        .unwrap();
    repo.set_source(&class, "src/main.rs:1-1").unwrap();
    repo.add_file("src/main.rs").unwrap();

    let index = repo.index_snapshot().unwrap();
    for qname in [
        "technical",
        "technical/file",
        "technical/file/src/main.rs",
        "technical/directory",
        "technical/directory/src",
        class.as_str(),
    ] {
        assert!(
            index.get(SymbolHash::of(qname)).is_some(),
            "{qname} was not staged"
        );
    }
    assert!(
        index
            .get(SymbolHash::of("technical/file/src/other.rs"))
            .is_none(),
        "a file this path does not name was staged"
    );
}

/// The judgement every place makes - does the file earn the name it is stored under - has
/// four answers ([`crate::pack::Occupant`]), and a name under a file whose records earn no
/// name is one this repository serves nothing from: a transfer carries the set that earns
/// it, and the publication takes the name for it.
#[test]
fn a_name_a_file_without_a_record_set_holds_is_free_for_the_set_it_earns() {
    let local_dir = TempDir::new().unwrap();
    let local = Repository::init(local_dir.path()).unwrap();
    local.create_technical_system("one").unwrap();
    assert!(local.pack_arrivals().unwrap() > 0);
    let carried = local.find_by_qname("technical/one").unwrap();
    let arriving = local.pack_files().unwrap();
    assert_eq!(arriving.len(), 1);
    let name = crate::pack::stored_name(&arriving[0]).unwrap();

    let remote_dir = TempDir::new().unwrap();
    let remote = Repository::init(remote_dir.path()).unwrap();
    let target = remote
        .dir()
        .join("packs")
        .join(format!("{}.pack", name.to_hex()));
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    // A pack a writer was killed in the middle of: the header promises records the file
    // does not hold, so the file is there and nothing can be served from it.
    fs::write(
        &target,
        [b"PAK2".as_slice(), &[1], &3u32.to_le_bytes()].concat(),
    )
    .unwrap();
    assert_eq!(
        crate::pack::occupant(&target, name),
        crate::pack::Occupant::Unreadable
    );

    assert!(
        remote.publish_packs_of(&local).unwrap() > 0,
        "the set the transfer came for was skipped for a file that holds no set at all"
    );
    assert_eq!(
        crate::pack::stored_name(&target).unwrap(),
        name,
        "the set that arrived is not stored under the name it earns"
    );
    assert!(
        remote
            .has_packed_record(PackKind::Object, carried.0)
            .unwrap(),
        "the records of the arriving pack never arrived"
    );
}

/// A write is killed inside `tmp/` - the pack a push repacks is the largest
/// file one operation writes - and no other path looks there, so `gc` has to
/// collect it. What still has a writer is left alone: the file is held while it
/// is being filled.
#[test]
fn a_gc_collects_the_temporary_file_of_a_killed_writer() {
    use std::io::Write;

    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let tmp = repo.dir().join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    // What a writer killed between creating the name and publishing it leaves:
    // the file, with nobody holding it.
    let leftover = crate::util::unique_tmp_path(&tmp, crate::util::TEMPORARY_PREFIX);
    fs::write(&leftover, b"a pack that was never published").unwrap();
    // A write that is still running keeps its file.
    let running = crate::util::write_temporary(&tmp, |file| {
        file.write_all(b"a pack being rewritten")?;
        Ok(())
    })
    .unwrap();

    repo.gc().unwrap();
    assert!(
        !leftover.exists(),
        "gc kept the file of a writer that was killed"
    );
    assert!(
        running.path().is_file(),
        "gc removed a file that is still being written"
    );
    let given_up = running.path().to_owned();
    drop(running);
    assert!(
        !given_up.exists(),
        "a write that was given up left its file behind"
    );

    // Opening is not a sweep point: a server opens the repository to answer one
    // request, and the sweep takes the lock every publish takes, so what a killed
    // writer left waits for maintenance (`gc`, and the sweep an initialisation does
    // before it claims).
    let leftover = crate::util::unique_tmp_path(&tmp, crate::util::TEMPORARY_PREFIX);
    fs::write(&leftover, b"another pack that was never published").unwrap();
    drop(repo);
    let repo = Repository::open(temp.path()).unwrap();
    assert!(
        leftover.exists(),
        "opening the repository swept the file of a killed writer"
    );
    assert!(repo.dir().join("tmp").is_dir());
    repo.gc().unwrap();
    assert!(
        !leftover.exists(),
        "gc kept the file of a killed writer that opening left alone"
    );
}

/// A published worktree table points at the current version of every object it
/// names, and one edit has to move a chain of them: the module, the list that
/// holds it, the system that holds the list. The rewrite therefore cannot stop
/// at the objects it rewrote first - what points at those has to be revisited
/// as well, however deep the chain runs.
#[test]
fn an_edit_moves_every_reference_that_points_at_what_it_changed() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.create_technical_module("technical/app", "core")
        .unwrap();
    repo.set_strings(
        "technical/app/core",
        "responsibilities",
        &["run the loop".to_string()],
    )
    .unwrap();

    let table = repo.worktree_snapshot().unwrap();
    let mut checked = 0;
    for (_, hash) in table.entries() {
        let object = repo.read(*hash).unwrap();
        for value in object.references() {
            let target = repo.read(value).unwrap();
            assert_eq!(
                table.get(target.qname()),
                Some(value),
                "{} points at an old version of {}",
                repo.resolve(object.qname()).unwrap(),
                repo.resolve(target.qname()).unwrap(),
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "the table holds no references to check");
}

/// Run git in `dir`; a refusal fails the test with git's own message.
fn git_in(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
}

/// Run git in `dir` and return what it wrote.
fn git_out(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A source repository: one commit on `main`, and a `feature` branch whose commit adds
/// `feature.txt` on top of it.
fn source_with_a_feature_branch() -> TempDir {
    let source = TempDir::new().unwrap();
    git_in(source.path(), &["init", "--quiet"]);
    git_in(source.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git_in(source.path(), &["config", "user.email", "test@example.com"]);
    git_in(source.path(), &["config", "user.name", "Tester"]);
    fs::write(source.path().join("README.md"), "source\n").unwrap();
    git_in(source.path(), &["add", "README.md"]);
    git_in(source.path(), &["commit", "-q", "-m", "initial"]);
    git_in(source.path(), &["checkout", "-q", "-b", "feature"]);
    fs::write(source.path().join("feature.txt"), "feature\n").unwrap();
    git_in(source.path(), &["add", "feature.txt"]);
    git_in(source.path(), &["commit", "-q", "-m", "feature"]);
    git_in(source.path(), &["checkout", "-q", "main"]);
    source
}

/// An arche workspace recording `source` as its source URL, with the bare cache a
/// linked layout is materialised from and no `.git` of its own yet.
fn workspace_with_a_source_cache(source: &Path, workspace: &Path) -> Repository {
    let repo = Repository::init(workspace).unwrap();
    repo.set_source_url(source.to_str().unwrap()).unwrap();
    drop(repo);
    let repo = Repository::open(workspace).unwrap();
    git_in(
        workspace,
        &[
            "clone",
            "--quiet",
            "--bare",
            source.to_str().unwrap(),
            ".arche/source.git",
        ],
    );
    repo
}

/// The workspace's `.git` pointer file, after the migration replaced a linked pointer
/// with a normal git directory.
#[test]
fn a_landed_source_worktree_points_back_at_the_workspace() {
    let source = source_with_a_feature_branch();
    let workspace = TempDir::new().unwrap();
    let repo = workspace_with_a_source_cache(source.path(), workspace.path());

    assert_eq!(repo.source_worktree().unwrap(), workspace.path());
    assert_eq!(
        fs::read_to_string(workspace.path().join("README.md")).unwrap(),
        "source\n"
    );

    let admin = workspace.path().join(".arche/source.git/worktrees/root");
    let pointer = fs::read_to_string(admin.join("gitdir")).unwrap();
    let pointer = admin.join(pointer.trim());
    assert_eq!(
        fs::canonicalize(&pointer).ok(),
        fs::canonicalize(workspace.path().join(".git")).ok(),
        "{} does not resolve to the workspace's .git",
        pointer.display()
    );
    let listed = git_out(workspace.path(), &["worktree", "list", "--porcelain"]);
    assert!(
        !listed.contains("prunable"),
        "git worktree list calls the source worktree prunable:\n{listed}"
    );
    git_in(workspace.path(), &["worktree", "prune"]);
    assert!(
        admin.join("HEAD").is_file(),
        "git worktree prune removed the admin directory the workspace's .git points at"
    );
    git_in(workspace.path(), &["rev-parse", "HEAD"]);
}

/// Fetch, then check out: the flow `help/source.md` documents has to work with the
/// exclude rule arche just wrote, while a change the user made still refuses it.
#[test]
fn a_fetched_source_can_be_checked_out_and_reports_clean() {
    let source = source_with_a_feature_branch();
    let workspace = TempDir::new().unwrap();
    let repo = Repository::init(workspace.path()).unwrap();
    repo.set_source_url(source.path().to_str().unwrap())
        .unwrap();
    drop(repo);
    let repo = Repository::open(workspace.path()).unwrap();
    repo.source_fetch().unwrap();

    let ignore = fs::read_to_string(workspace.path().join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|line| line.trim() == ".arche/"));
    assert_eq!(
        repo.source_status().unwrap().trim(),
        "",
        "the exclude rule arche wrote itself is reported as an uncommitted change"
    );

    let main = git_out(workspace.path(), &["rev-parse", "HEAD"]);
    repo.source_checkout("feature").unwrap();
    assert_eq!(
        fs::read_to_string(workspace.path().join("feature.txt")).unwrap(),
        "feature\n"
    );
    assert_eq!(
        repo.source_changes(Some(main.trim())).unwrap(),
        "A\tfeature.txt\n",
        "source changes did not report what the checkout brought"
    );

    fs::write(workspace.path().join("README.md"), "edited\n").unwrap();
    let error = repo.source_checkout("main").unwrap_err().to_string();
    assert!(error.contains("uncommitted changes"), "{error}");
    fs::write(workspace.path().join("README.md"), "source\n").unwrap();

    // A `.gitignore` edit that goes beyond arche's own rule is the user's change.
    let mut ignore = fs::read_to_string(workspace.path().join(".gitignore")).unwrap();
    ignore.push_str("node_modules/\n");
    fs::write(workspace.path().join(".gitignore"), ignore).unwrap();
    let error = repo.source_checkout("main").unwrap_err().to_string();
    assert!(
        error.contains("uncommitted changes"),
        "a user's own .gitignore edit did not refuse the checkout: {error}"
    );
    assert!(
        repo.source_status().unwrap().contains(".gitignore"),
        "a user's own .gitignore edit is missing from source status"
    );
}

/// A linked layout whose workspace moved to a commit no fetched ref names: the
/// migration has to carry that commit over, not switch the files to a fetched branch.
#[test]
fn migrating_a_linked_source_keeps_the_commit_the_workspace_is_on() {
    let source = source_with_a_feature_branch();
    let workspace = TempDir::new().unwrap();
    let repo = workspace_with_a_source_cache(source.path(), workspace.path());
    repo.source_worktree().unwrap();
    assert!(workspace.path().join(".git").is_file());
    // The exclude rule committed, so the worktree is clean by plain `git status` as well:
    // what refuses this migration is the commit, not arche's own `.gitignore`.
    git_in(workspace.path(), &["add", ".gitignore"]);
    git_in(
        workspace.path(),
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Tester",
            "commit",
            "-q",
            "-m",
            "arche exclude",
        ],
    );

    fs::write(workspace.path().join("local.txt"), "local\n").unwrap();
    git_in(workspace.path(), &["add", "local.txt"]);
    git_in(
        workspace.path(),
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Tester",
            "commit",
            "-q",
            "-m",
            "local",
        ],
    );
    let head = git_out(workspace.path(), &["rev-parse", "HEAD"]);

    repo.source_fetch().unwrap();

    assert!(
        workspace.path().join(".git").is_dir(),
        "the linked pointer was not replaced by a normal git directory"
    );
    assert_eq!(
        git_out(workspace.path(), &["rev-parse", "HEAD"]),
        head,
        "the migration moved the workspace off its commit"
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join("local.txt")).unwrap(),
        "local\n"
    );
    assert!(
        !workspace.path().join(".arche/source.git").exists(),
        "the cache the linked layout used is still there"
    );
    assert_eq!(repo.source_status().unwrap().trim(), "");
    repo.source_checkout("feature").unwrap();
}

/// A migration that cannot carry the workspace's commit fails with the pointer, HEAD
/// and files it found - never with `.git` already replaced and the files switched to a
/// fetched branch.
#[test]
fn a_migration_that_cannot_carry_the_commit_leaves_the_linked_layout_alone() {
    let source = source_with_a_feature_branch();
    let workspace = TempDir::new().unwrap();
    let repo = workspace_with_a_source_cache(source.path(), workspace.path());
    repo.source_worktree().unwrap();
    // Committed, so plain `git status` is clean too: what this migration refuses is the
    // commit it cannot carry, not arche's own `.gitignore`.
    git_in(workspace.path(), &["add", ".gitignore"]);
    git_in(
        workspace.path(),
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Tester",
            "commit",
            "-q",
            "-m",
            "arche exclude",
        ],
    );

    fs::write(workspace.path().join("local.txt"), "local\n").unwrap();
    git_in(workspace.path(), &["add", "local.txt"]);
    git_in(
        workspace.path(),
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Tester",
            "commit",
            "-q",
            "-m",
            "local",
        ],
    );
    let head = git_out(workspace.path(), &["rev-parse", "HEAD"]);
    let pointer = fs::read_to_string(workspace.path().join(".git")).unwrap();
    let local = fs::read_to_string(workspace.path().join("local.txt")).unwrap();
    // The commit is there, the file it contains is not: carrying it over is refused, and
    // that is known before the linked pointer is touched.
    let blob = git_out(workspace.path(), &["rev-parse", "HEAD:local.txt"]);
    let blob = blob.trim();
    let object = workspace.path().join(format!(
        ".arche/source.git/objects/{}/{}",
        &blob[..2],
        &blob[2..]
    ));
    fs::remove_file(&object).unwrap();

    let error = repo.source_fetch().unwrap_err().to_string();
    assert!(
        error.contains(head.trim()),
        "the failure does not name the commit it could not carry: {error}"
    );

    assert!(
        workspace.path().join(".git").is_file(),
        "the migration replaced the linked pointer before it had the commit"
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join(".git")).unwrap(),
        pointer
    );
    assert_eq!(git_out(workspace.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read_to_string(workspace.path().join("local.txt")).unwrap(),
        local
    );
    assert!(
        workspace
            .path()
            .join(".arche/source.git/worktrees/root")
            .is_dir()
    );
    let staged = fs::read_dir(workspace.path().join(".arche"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("source-migrate")
        });
    assert!(
        !staged,
        "the failed migration left its staging directory behind"
    );
    repo.source_worktree().unwrap();
}
