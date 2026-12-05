use async_trait::async_trait;
use foundry_app::ports::ArcheProvisioner;
use std::path::{Path, PathBuf};

/// Move the legacy Arche branch `source` to `main`.
///
/// New repositories are created on `main`, so this is only needed once for
/// repositories created before the rename. When `main` already has a divergent
/// history (for example after an explicit baseline move), `main` is
/// authoritative and the legacy `source` ref is left untouched.
pub fn migrate_source_branch_to_main(path: &Path) -> Result<bool, String> {
    let repo = arche_core::Repository::open(path)
        .map_err(|error| format!("open Arche repository {}: {error}", path.display()))?;
    let Some(source) = repo
        .ref_hash("refs/heads/source")
        .map_err(|error| format!("read source branch: {error}"))?
    else {
        return Ok(false);
    };
    if let Some(main) = repo
        .ref_hash("refs/heads/main")
        .map_err(|error| format!("read main branch: {error}"))?
        && main != source
        && !repo
            .is_ancestor(main, source)
            .map_err(|error| format!("compare source and main: {error}"))?
    {
        tracing::warn!(
            path = %path.display(),
            "main and source have diverged; keeping main and leaving source untouched"
        );
        return Ok(false);
    }
    repo.set_ref("refs/heads/main", source)
        .map_err(|error| format!("move main to source: {error}"))?;
    repo.set_head("main")
        .map_err(|error| format!("set HEAD to main: {error}"))?;
    repo.branch_delete("source")
        .map_err(|error| format!("delete legacy source branch: {error}"))?;
    Ok(true)
}

/// Add the interaction space skeleton to `main` for repositories created
/// before that space existed. Older repositories only get the roots injected
/// into their worktree when the repository is opened; branch readers never see
/// them.
pub fn migrate_interaction_skeleton(path: &Path) -> Result<bool, String> {
    let repo = arche_core::Repository::open(path)
        .map_err(|error| format!("open Arche repository {}: {error}", path.display()))?;
    repo.ensure_interaction_skeleton_commit("main", "foundry")
        .map(|commit| commit.is_some())
        .map_err(|error| format!("add interaction skeleton to main: {error}"))
}

/// Whether `branch` exists in the Arche repository at `path`.
///
/// The database says which branch a project's Arche pages read
/// (`projects.arche_branch`), but only the repository knows whether that branch
/// is there. The one-time `0073_arche_main_branch.sql` migration flipped the
/// column to `main` for every project while the ref move happens separately (and
/// is skipped when the repository is not mounted or `main` and `source` have
/// diverged), so this is what turns "the configuration says `main`" into a check
/// against the repository instead of an assumption.
pub fn branch_exists(path: &Path, branch: &str) -> Result<bool, String> {
    let repo = arche_core::Repository::open(path)
        .map_err(|error| format!("open Arche repository {}: {error}", path.display()))?;
    repo.ref_hash(&format!("refs/heads/{branch}"))
        .map(|hash| hash.is_some())
        .map_err(|error| format!("read branch {branch}: {error}"))
}

pub fn host_ip() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| {
            socket.connect("8.8.8.8:80")?;
            Ok(socket.local_addr()?.ip().to_string())
        })
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

/// Provision new projects as Arche repositories.
///
/// Arche stores one repository per project under the collection root the
/// console reads.
pub struct ArcheRepositoryProvisioner {
    root: PathBuf,
    ssh_base: String,
}

impl ArcheRepositoryProvisioner {
    pub fn new(root: PathBuf, ssh_base: impl Into<String>) -> Self {
        Self {
            root,
            ssh_base: ssh_base.into().trim_end_matches('/').to_string(),
        }
    }
}

#[async_trait]
impl ArcheProvisioner for ArcheRepositoryProvisioner {
    async fn create_arche(
        &self,
        repo: &str,
        branch: &str,
        source_url: &str,
    ) -> Result<String, String> {
        if repo.is_empty() || repo.contains('/') || repo.contains("..") {
            return Err(format!("invalid Arche repository name: {repo}"));
        }
        let root = self.root.clone();
        let name = repo.to_owned();
        let branch = branch.to_owned();
        let source_url = source_url.to_owned();
        let url = format!("{}/{}", self.ssh_base, repo);
        tokio::task::spawn_blocking(move || {
            let path = root.join(&name);
            // "`.arche` is there" is not "this project is provisioned": `arche-core`
            // tells a finished repository apart from an initialisation that was killed
            // before it published one (`lifecycle::Occupancy`), and `Repository::open`
            // refuses the latter - the state a SIGKILL, an OOM kill or a stopped
            // container leaves between the claim and the bootstrap commit. This
            // provisioner is the retry the caller has for this project, so a claim
            // nobody owns is filled again here (`init_with_source` takes it over)
            // instead of being answered as an existing project: a leftover left in
            // that state opens on no path (every reader, `api-http` and the migrate_*
            // steps included, starts with `Repository::open`) and the retry is what
            // the lease was added for.
            let repo = if path.join(".arche").is_dir() {
                match arche_core::Repository::open(&path) {
                    Ok(repo) => repo,
                    // Not a repository: either a claim that never finished, whose free
                    // lease the initialisation fills again, or damage to a repository,
                    // which no initialisation may fill and the initialiser refuses.
                    Err(open_error) => {
                        match arche_core::Repository::init_with_source(&path, Some(&source_url)) {
                            Ok(repo) => repo,
                            Err(error) => {
                                return Err(format!(
                                    "create Arche repository {}: {error}; it was left as: {open_error}",
                                    path.display()
                                ));
                            }
                        }
                    }
                }
            } else if path.exists() {
                return Err(format!(
                    "{} already exists and is not an Arche repository",
                    path.display()
                ));
            } else {
                std::fs::create_dir_all(&root)
                    .map_err(|error| format!("create {}: {error}", root.display()))?;
                arche_core::Repository::init_with_source(&path, Some(&source_url)).map_err(
                    |error| format!("create Arche repository {}: {error}", path.display()),
                )?
            };
            let current = repo
                .current_branch()
                .map_err(|error| format!("read Arche branch {}: {error}", path.display()))?;
            let exists = repo
                .branch_list()
                .map_err(|error| format!("list Arche branches {}: {error}", path.display()))?
                .iter()
                .any(|candidate| candidate == &branch);
            if !branch.trim().is_empty() && branch != current && !exists {
                repo.branch_create(&branch)
                    .map_err(|error| format!("create Arche branch {branch}: {error}"))?;
            }
            Ok(url)
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Undo `create_arche` for a project whose row was never written.
    async fn delete_arche(&self, repo: &str) -> Result<(), String> {
        if repo.is_empty() || repo.contains('/') || repo.contains("..") {
            return Err(format!("invalid Arche repository name: {repo}"));
        }
        let path = self.root.join(repo);
        tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("remove {}: {error}", path.display())),
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

/// The Arche branch a task of `workflow` publishes to, or `None` for workflows
/// that do not write to the Arche repository.
///
/// This is the `workflow -> branch` table the delivery reconciliation asks
/// about: it lives next to the repository code that creates and reads those
/// branches rather than in the composition root.
pub(crate) fn branch_for_workflow(workflow: &str, task_id: uuid::Uuid) -> Option<String> {
    match workflow {
        "goal_clarification" => Some(format!("project-document-{task_id}")),
        "requirements_analysis" | "requirement_design" => Some(format!("requirements/{task_id}")),
        "interaction_design" => Some(format!("interaction/{task_id}")),
        "visual_design" => Some(format!("visual/{task_id}")),
        "architecture_design" => Some(format!("architecture/{task_id}")),
        "detailed_design" => Some(format!("detail/{task_id}")),
        "design" => Some(format!("design/{task_id}")),
        "design_change" => Some(format!("design-change/{task_id}")),
        "design_correction" => Some(format!("design-correction/{task_id}")),
        "design_baseline" => Some(format!("design-baseline/{task_id}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn provisions_an_arche_repository() {
        let temp = tempfile::TempDir::new().unwrap();
        let provisioner = ArcheRepositoryProvisioner::new(
            temp.path().to_path_buf(),
            "ssh://foundry-arche@example.test",
        );
        let id = "01900000-0000-7000-8000-000000000001";
        let url = provisioner
            .create_arche(id, "main", "https://example.test/repo.git")
            .await
            .unwrap();
        assert_eq!(url, format!("ssh://foundry-arche@example.test/{id}"));

        let path = temp.path().join(id);
        assert!(path.join(".arche").is_dir());
        let repo = arche_core::Repository::open(&path).unwrap();
        assert!(repo.branch_list().unwrap().contains(&"main".to_owned()));
        assert!(!repo.branch_list().unwrap().contains(&"source".to_owned()));

        // Provisioning the same project again is idempotent.
        let again = provisioner
            .create_arche(id, "main", "https://example.test/repo.git")
            .await
            .unwrap();
        assert_eq!(again, url);
    }

    /// A provisioning that was killed between claiming `.arche` and publishing the
    /// bootstrap commit is filled again, not answered as an existing project.
    ///
    /// That leftover is `Occupancy::Unfinished`: `.arche` is there, its `init.lock` is
    /// free because the kernel released it with the process, and there is no head ref,
    /// index or worktree. `Repository::open` refuses it, so a provisioner that only
    /// looked at the directory would return `Ok` for a project no reader can open -
    /// `api-http` and the migrate_* steps both start with `open` - and the retry the
    /// caller has would never run.
    #[tokio::test]
    async fn fills_an_initialisation_that_never_finished() {
        let temp = tempfile::TempDir::new().unwrap();
        let provisioner = ArcheRepositoryProvisioner::new(
            temp.path().to_path_buf(),
            "ssh://foundry-arche@example.test",
        );
        let id = "01900000-0000-7000-8000-000000000002";
        let path = temp.path().join(id);
        std::fs::create_dir_all(path.join(".arche")).unwrap();
        std::fs::write(path.join(".arche/init.lock"), b"").unwrap();
        assert!(
            arche_core::Repository::open(&path).is_err(),
            "the test's leftover opens as a repository, so it is not the one under test"
        );

        let url = provisioner
            .create_arche(id, "main", "https://example.test/repo.git")
            .await
            .unwrap();
        assert_eq!(url, format!("ssh://foundry-arche@example.test/{id}"));
        let repo = arche_core::Repository::open(&path).unwrap();
        assert!(repo.branch_list().unwrap().contains(&"main".to_owned()));
        assert!(repo.head_commit().is_ok());
    }

    #[test]
    fn interaction_skeleton_migration_is_idempotent() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("repo");
        arche_core::Repository::init(&path).unwrap();
        assert!(!migrate_interaction_skeleton(&path).unwrap());
    }

    #[test]
    fn moves_legacy_source_branch_to_main() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("repo");
        let repo = arche_core::Repository::init_with_source(&path, None).unwrap();
        repo.branch_create("source").unwrap();
        repo.checkout("source", false).unwrap();
        let source_head = repo
            .commit_index_as("advance source", true, "test")
            .unwrap();
        repo.checkout("main", false).unwrap();

        assert!(migrate_source_branch_to_main(&path).unwrap());

        let repo = arche_core::Repository::open(&path).unwrap();
        assert_eq!(repo.ref_hash("refs/heads/main").unwrap(), Some(source_head));
        assert!(repo.ref_hash("refs/heads/source").unwrap().is_none());
        assert_eq!(repo.current_branch().unwrap(), "main");

        // Running the migration again is a no-op.
        assert!(!migrate_source_branch_to_main(&path).unwrap());
    }

    #[test]
    fn keeps_a_diverged_source_branch() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("repo");
        let repo = arche_core::Repository::init_with_source(&path, None).unwrap();
        repo.branch_create("source").unwrap();
        repo.checkout("source", false).unwrap();
        let source_head = repo
            .commit_index_as("advance source", true, "test")
            .unwrap();
        repo.checkout("main", false).unwrap();
        let main_head = repo.commit_index_as("advance main", true, "test").unwrap();

        assert!(!migrate_source_branch_to_main(&path).unwrap());

        let repo = arche_core::Repository::open(&path).unwrap();
        assert_eq!(repo.ref_hash("refs/heads/main").unwrap(), Some(main_head));
        assert_eq!(
            repo.ref_hash("refs/heads/source").unwrap(),
            Some(source_head)
        );
    }

    #[tokio::test]
    async fn reads_whether_a_configured_branch_exists() {
        let temp = tempfile::TempDir::new().unwrap();
        let provisioner = ArcheRepositoryProvisioner::new(
            temp.path().to_path_buf(),
            "ssh://foundry-arche@example.test",
        );
        let id = "01900000-0000-7000-8000-000000000002";
        provisioner
            .create_arche(id, "main", "https://example.test/repo.git")
            .await
            .unwrap();
        let path = temp.path().join(id);
        assert!(branch_exists(&path, "main").unwrap());
        assert!(!branch_exists(&path, "legacy").unwrap());
    }
}
