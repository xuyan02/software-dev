use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    #[default]
    Active,
    Archived,
}

impl ProjectStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Viewer,
    Member,
    Maintainer,
    Owner,
}

impl ProjectRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Member => "member",
            Self::Maintainer => "maintainer",
            Self::Owner => "owner",
        }
    }

    pub fn can_contribute(self) -> bool {
        self >= Self::Member
    }

    pub fn can_dispose(self) -> bool {
        self >= Self::Maintainer
    }

    pub fn can_manage_members(self) -> bool {
        self == Self::Owner
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMember {
    pub account_id: Uuid,
    pub role: ProjectRole,
    #[serde(default)]
    pub revoked_identities: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub added_at: OffsetDateTime,
}

/// Capsule profile used by the final-artifact test executor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleProfile {
    /// Command-line artifact: shell, environment, exit codes.
    #[default]
    Cli,
    /// HTTP/API artifact: shell plus real requests; no browser.
    Api,
    /// Web/UI artifact: headless browser, screenshots.
    Web,
    /// Desktop/GUI artifact: desktop capsule with screenshot and input.
    Desktop,
}

impl CapsuleProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Api => "api",
            Self::Web => "web",
            Self::Desktop => "desktop",
        }
    }
}

impl std::str::FromStr for CapsuleProfile {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "cli" => Ok(Self::Cli),
            "api" => Ok(Self::Api),
            "web" => Ok(Self::Web),
            "desktop" => Ok(Self::Desktop),
            other => Err(format!("unknown capsule profile {other:?}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Git repository this project works on. This is the Fornax-hosted
    /// repository, not the upstream it was imported from.
    #[serde(default)]
    pub git_repository: String,
    /// Upstream repository the hosted repository was imported from. Empty
    /// when the project was created without one.
    #[serde(default)]
    pub git_upstream: String,
    /// Branch of the git repository this project reads and writes.
    #[serde(default = "default_branch")]
    pub git_branch: String,
    /// Concrete remote URL of this project's arche repository.
    #[serde(default)]
    pub arche_url: String,
    /// Branch of the project's Arche repository.
    #[serde(default = "default_branch")]
    pub arche_branch: String,
    /// Test/development switch: auto-approve human review stages for this
    /// project's tasks. Normal workflow transitions still run.
    #[serde(default)]
    pub skip_human_review: bool,
    /// How many `code_develop` children the development iteration may have
    /// active at once. The planner creates up to this many and the waiting
    /// stage resumes planning as soon as a slot is free.
    #[serde(default = "default_development_concurrency")]
    pub development_concurrency: u32,
    /// Capsule used by the final-artifact test executor.
    #[serde(default)]
    pub test_capsule: CapsuleProfile,
    pub status: ProjectStatus,
    #[serde(default)]
    pub root_task_id: Option<Uuid>,
    #[serde(default)]
    pub members: Vec<ProjectMember>,
    pub version: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

pub const DEFAULT_BRANCH: &str = "main";

/// The arche branch is a fixed platform contract, not a project
/// setting. Foundry always reads and writes this branch.
pub const ARCHE_BRANCH: &str = "main";

fn default_branch() -> String {
    DEFAULT_BRANCH.to_owned()
}

pub const DEFAULT_DEVELOPMENT_CONCURRENCY: u32 = 1;

fn default_development_concurrency() -> u32 {
    DEFAULT_DEVELOPMENT_CONCURRENCY
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("project validation failed: {}", .0.join("; "))]
pub struct ProjectValidationError(pub Vec<String>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectError {
    #[error("account {0} is already a member")]
    AlreadyMember(Uuid),
    #[error("account {0} is not a member")]
    NotAMember(Uuid),
    #[error("a project must keep at least one owner")]
    LastOwner,
    #[error("project is archived")]
    Archived,
}

/// Longest repository address accepted.
///
/// The address is echoed into pages, command lines and the source cache key;
/// git itself has no useful upper bound.
const MAX_GIT_REPOSITORY_LEN: usize = 2048;

/// Explain why `value` cannot be a git remote address, or `None` when it can.
///
/// The value is handed to git as a remote (`git clone --bare -- <value>` in the
/// source cache, `git remote add` in the Arche provisioner), and git's own
/// transports include `ext::`, which runs the rest of the URL as a shell command,
/// plus `file://` and bare local paths, which read any repository on the host.
/// Creating a project only requires an account that is allowed to create
/// projects, so the accepted shape is limited to the transports this product
/// uses: `https://`, `ssh://` and the `user@host:path` form.
fn git_repository_problem(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some("git_repository cannot be empty".to_string());
    }
    if value.len() > MAX_GIT_REPOSITORY_LEN {
        return Some(format!(
            "git_repository must be at most {MAX_GIT_REPOSITORY_LEN} characters"
        ));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Some("git_repository cannot contain whitespace or control characters".to_string());
    }
    if let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("ssh://"))
    {
        let host = rest.split(['/', ':']).next().unwrap_or("");
        let path = rest.split_once('/').map(|(_, path)| path).unwrap_or("");
        if host.is_empty() || path.is_empty() {
            return Some("git_repository must name a host and a path".to_string());
        }
        return None;
    }
    if let Some((user, rest)) = value.split_once('@')
        && !user.is_empty()
        && !user.contains(['/', ':', '@'])
        && let Some((host, path)) = rest.split_once(':')
        && !host.is_empty()
        && !host.contains(['/', '@'])
        && !path.is_empty()
    {
        return None;
    }
    Some("git_repository must be an https://, ssh:// or user@host:path address".to_string())
}

impl Project {
    pub fn new(
        name: impl Into<String>,
        description: Option<String>,
        git_repository: impl Into<String>,
        owner_id: Uuid,
    ) -> Result<Self, ProjectValidationError> {
        let git_repository = git_repository.into().trim().to_string();
        let now = OffsetDateTime::now_utc();
        let project = Self {
            id: Uuid::now_v7(),
            name: name.into().trim().to_string(),
            description,
            git_upstream: git_repository.clone(),
            git_repository,
            git_branch: DEFAULT_BRANCH.to_owned(),
            arche_url: String::new(),
            arche_branch: ARCHE_BRANCH.to_owned(),
            skip_human_review: false,
            development_concurrency: DEFAULT_DEVELOPMENT_CONCURRENCY,
            test_capsule: CapsuleProfile::default(),
            status: ProjectStatus::Active,
            root_task_id: None,
            members: vec![ProjectMember {
                account_id: owner_id,
                role: ProjectRole::Owner,
                revoked_identities: Vec::new(),
                added_at: now,
            }],
            version: 1,
            created_at: now,
            updated_at: now,
        };
        project.validate()?;
        Ok(project)
    }

    pub fn validate(&self) -> Result<(), ProjectValidationError> {
        let mut errors = Vec::new();
        if self.name.trim().is_empty() {
            errors.push("name is required".to_string());
        }
        if self.git_branch.trim().is_empty() {
            errors.push("git branch is required".to_string());
        }
        if self.arche_branch.trim().is_empty() {
            errors.push("arche branch is required".to_string());
        }
        if self.members.is_empty() {
            errors.push("project must have at least one member".to_string());
        }
        if !self
            .members
            .iter()
            .any(|member| member.role == ProjectRole::Owner)
        {
            errors.push("project must have at least one owner".to_string());
        }
        let mut ids: Vec<Uuid> = self
            .members
            .iter()
            .map(|member| member.account_id)
            .collect();
        ids.sort();
        ids.dedup();
        if ids.len() != self.members.len() {
            errors.push("an account may appear only once in a project".to_string());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ProjectValidationError(errors))
        }
    }

    pub fn member(&self, account_id: Uuid) -> Option<&ProjectMember> {
        self.members
            .iter()
            .find(|member| member.account_id == account_id)
    }

    pub fn role_of(&self, account_id: Uuid) -> Option<ProjectRole> {
        self.member(account_id).map(|member| member.role)
    }

    /// The first owner is the project creator. The creator starts with every
    /// human identity and may revoke individual identities.
    pub fn creator_id(&self) -> Option<Uuid> {
        self.members
            .iter()
            .filter(|member| member.role == ProjectRole::Owner)
            .min_by_key(|member| (member.added_at, member.account_id))
            .map(|member| member.account_id)
    }

    pub fn set_member_identity(
        &mut self,
        account_id: Uuid,
        identity: &str,
        enabled: bool,
    ) -> Result<(), ProjectError> {
        // Every other write of this aggregate refuses an archived project, and an identity
        // switch decides which human may act as a human role: leaving it open kept the project
        // frozen in name only.
        if self.is_archived() {
            return Err(ProjectError::Archived);
        }
        let Some(member) = self
            .members
            .iter_mut()
            .find(|member| member.account_id == account_id)
        else {
            return Err(ProjectError::NotAMember(account_id));
        };
        member.revoked_identities.retain(|value| value != identity);
        if !enabled {
            member.revoked_identities.push(identity.to_string());
            member.revoked_identities.sort();
            member.revoked_identities.dedup();
        }
        // Who may act as a human role is a member change like the others: without the version
        // bump the optimistic-concurrency check in `save` always matches, so two switches
        // interleaved with another member write silently overwrite each other.
        self.touch();
        Ok(())
    }

    pub fn is_archived(&self) -> bool {
        self.status == ProjectStatus::Archived
    }

    /// The arche branch that may only move through an approved merge.
    pub fn is_protected_design_branch(&self, branch: &str) -> bool {
        branch == self.arche_branch.as_str() || matches!(branch, "main" | "master")
    }

    pub fn set_skip_human_review(
        &mut self,
        skip_human_review: bool,
    ) -> Result<(), ProjectValidationError> {
        if self.is_archived() {
            return Err(ProjectValidationError(vec![
                "archived projects cannot be edited".to_string(),
            ]));
        }
        self.skip_human_review = skip_human_review;
        self.touch();
        Ok(())
    }

    pub fn set_development_concurrency(
        &mut self,
        development_concurrency: u32,
    ) -> Result<(), ProjectValidationError> {
        if self.is_archived() {
            return Err(ProjectValidationError(vec![
                "archived projects cannot be edited".to_string(),
            ]));
        }
        if !(1..=20).contains(&development_concurrency) {
            return Err(ProjectValidationError(vec![
                "development_concurrency must be between 1 and 20".to_string(),
            ]));
        }
        self.development_concurrency = development_concurrency;
        self.touch();
        Ok(())
    }

    pub fn set_test_capsule(
        &mut self,
        test_capsule: CapsuleProfile,
    ) -> Result<(), ProjectValidationError> {
        if self.is_archived() {
            return Err(ProjectValidationError(vec![
                "archived projects cannot be edited".to_string(),
            ]));
        }
        self.test_capsule = test_capsule;
        self.touch();
        Ok(())
    }

    /// Set the two repository addresses. They are required by every design-space
    /// and source read (`repo_name`, `ensure_source`), so an explicit update path
    /// has to exist: provisioning fills them for new projects only.
    pub fn set_repositories(
        &mut self,
        arche_url: Option<String>,
        git_repository: Option<String>,
    ) -> Result<(), ProjectValidationError> {
        if self.is_archived() {
            return Err(ProjectValidationError(vec![
                "archived projects cannot be edited".to_string(),
            ]));
        }
        let mut errors = Vec::new();
        if let Some(arche_url) = arche_url {
            let arche_url = arche_url.trim().to_string();
            if arche_url.is_empty() {
                errors.push("arche_url cannot be empty".to_string());
            } else {
                // `arche_url` is a location key, not a display field: `ArcheAccess::repo_path`
                // resolves the design repository from its last path segment, and every
                // design-space read, merge request and branch delete goes through it. Taking
                // any other name let a project point its design space at *another* project's
                // directory (the reads only check that the directory exists, not who owns it)
                // or at one that was never provisioned (every read fails and the provisioned
                // directory becomes unreachable). The provisioner always names the directory
                // after the project id, so that is the only value this may hold.
                let name = arche_url
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("");
                if name != self.id.to_string() {
                    errors.push(format!(
                        "arche_url must point at this project's design repository (…/{}), got {arche_url}",
                        self.id
                    ));
                } else {
                    self.arche_url = arche_url;
                }
            }
        }
        if let Some(git_repository) = git_repository {
            let git_repository = git_repository.trim().to_string();
            match git_repository_problem(&git_repository) {
                Some(problem) => errors.push(problem),
                None => self.git_repository = git_repository,
            }
        }
        if !errors.is_empty() {
            return Err(ProjectValidationError(errors));
        }
        self.touch();
        Ok(())
    }

    pub fn update(
        &mut self,
        name: Option<String>,
        description: Option<Option<String>>,
        git_branch: Option<String>,
    ) -> Result<(), ProjectValidationError> {
        if self.is_archived() {
            return Err(ProjectValidationError(vec![
                "archived projects cannot be edited".to_string(),
            ]));
        }
        if let Some(name) = name {
            self.name = name.trim().to_string();
        }
        if let Some(description) = description {
            self.description = description.map(|value| value.trim().to_string());
        }
        if let Some(branch) = git_branch {
            self.git_branch = branch.trim().to_string();
        }
        self.touch();
        self.validate()
    }

    pub fn archive(&mut self) -> Result<(), ProjectError> {
        if self.is_archived() {
            return Ok(());
        }
        self.status = ProjectStatus::Archived;
        self.touch();
        Ok(())
    }

    pub fn activate(&mut self) -> Result<(), ProjectError> {
        self.status = ProjectStatus::Active;
        self.touch();
        Ok(())
    }

    pub fn add_member(&mut self, account_id: Uuid, role: ProjectRole) -> Result<(), ProjectError> {
        if self.is_archived() {
            return Err(ProjectError::Archived);
        }
        if self.member(account_id).is_some() {
            return Err(ProjectError::AlreadyMember(account_id));
        }
        self.members.push(ProjectMember {
            account_id,
            role,
            revoked_identities: Vec::new(),
            added_at: OffsetDateTime::now_utc(),
        });
        self.touch();
        Ok(())
    }

    pub fn set_member_role(
        &mut self,
        account_id: Uuid,
        role: ProjectRole,
    ) -> Result<(), ProjectError> {
        if self.is_archived() {
            return Err(ProjectError::Archived);
        }
        let index = self
            .members
            .iter()
            .position(|member| member.account_id == account_id)
            .ok_or(ProjectError::NotAMember(account_id))?;
        if self.members[index].role == ProjectRole::Owner
            && role != ProjectRole::Owner
            && self.owner_count() == 1
        {
            return Err(ProjectError::LastOwner);
        }
        self.members[index].role = role;
        self.touch();
        Ok(())
    }

    pub fn remove_member(&mut self, account_id: Uuid) -> Result<(), ProjectError> {
        if self.is_archived() {
            return Err(ProjectError::Archived);
        }
        let index = self
            .members
            .iter()
            .position(|member| member.account_id == account_id)
            .ok_or(ProjectError::NotAMember(account_id))?;
        if self.members[index].role == ProjectRole::Owner && self.owner_count() == 1 {
            return Err(ProjectError::LastOwner);
        }
        self.members.remove(index);
        self.touch();
        Ok(())
    }

    fn owner_count(&self) -> usize {
        self.members
            .iter()
            .filter(|member| member.role == ProjectRole::Owner)
            .count()
    }

    fn touch(&mut self) {
        self.version = self.version.saturating_add(1);
        self.updated_at = OffsetDateTime::now_utc();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> Project {
        Project::new(
            "Payments",
            None,
            "git@example.com:test/repo.git",
            Uuid::now_v7(),
        )
        .unwrap()
    }

    #[test]
    fn new_project_allows_an_empty_upstream() {
        // The hosted repository URL is assigned by the Git provisioner; the
        // upstream URL is optional.
        let project = Project::new("Payments", None, "  ", Uuid::now_v7()).unwrap();
        assert!(project.git_repository.is_empty());
        assert!(project.git_upstream.is_empty());
    }

    #[test]
    fn a_git_repository_address_is_limited_to_the_transports_git_is_given() {
        // `git clone` runs `ext::` URLs as shell commands and reads local paths,
        // and this field is set by whoever creates the project.
        for address in [
            "ext::sh -c id",
            "file:///srv/git/repo.git",
            "/srv/git/repo.git",
            "http://example.com/repo.git",
            "https://example.com",
            "https://",
            "git@",
            "git@example.com",
            "git@exa mple.com:repo.git",
        ] {
            assert!(
                git_repository_problem(address).is_some(),
                "{address} must be refused"
            );
        }
        for address in [
            "https://example.com/acme/repo.git",
            "ssh://git@example.com/acme/repo.git",
            "ssh://git@example.com:2222/repo.git",
            "git@example.com:acme/repo.git",
        ] {
            assert!(
                git_repository_problem(address).is_none(),
                "{address} must be accepted"
            );
        }
    }

    #[test]
    fn new_project_has_an_owner() {
        let project = project();
        let owner = project.members[0].account_id;
        assert_eq!(project.role_of(owner), Some(ProjectRole::Owner));
        assert_eq!(project.status, ProjectStatus::Active);
        assert_eq!(project.git_branch, "main");
        assert_eq!(project.arche_branch, ARCHE_BRANCH);
        assert_eq!(project.test_capsule, CapsuleProfile::Cli);
    }

    #[test]
    fn capsule_profiles_round_trip() {
        for profile in [
            CapsuleProfile::Cli,
            CapsuleProfile::Api,
            CapsuleProfile::Web,
            CapsuleProfile::Desktop,
        ] {
            assert_eq!(profile.as_str().parse::<CapsuleProfile>(), Ok(profile));
        }
        assert!("browser".parse::<CapsuleProfile>().is_err());
    }

    #[test]
    fn revoking_an_identity_bumps_the_version() {
        // An identity switch decides who may act as a human role, so it has to take part in the
        // aggregate's optimistic concurrency like every other member write.
        let mut project = project();
        let creator = project.creator_id().expect("creator");
        let version = project.version;
        let updated_at = project.updated_at;
        project
            .set_member_identity(creator, "arche_reviewer", false)
            .unwrap();
        assert_eq!(project.version, version + 1);
        assert!(project.updated_at > updated_at);
    }

    #[test]
    fn creator_can_revoke_and_restore_an_identity() {
        let mut project = project();
        let creator = project.creator_id().expect("creator");
        project
            .set_member_identity(creator, "arche_reviewer", false)
            .unwrap();
        assert_eq!(
            project.member(creator).unwrap().revoked_identities,
            vec!["arche_reviewer".to_string()]
        );
        project
            .set_member_identity(creator, "arche_reviewer", true)
            .unwrap();
        assert!(
            project
                .member(creator)
                .unwrap()
                .revoked_identities
                .is_empty()
        );
    }

    #[test]
    fn branches_can_be_updated_but_not_empty() {
        let mut project = project();
        project
            .update(None, None, Some("release".to_string()))
            .unwrap();
        assert_eq!(project.git_branch, "release");
        assert_eq!(project.arche_branch, ARCHE_BRANCH);
        assert!(project.update(None, None, Some("  ".to_string())).is_err());
    }

    #[test]
    fn cannot_remove_last_owner() {
        let mut project = project();
        let owner = project.members[0].account_id;
        assert!(matches!(
            project.remove_member(owner),
            Err(ProjectError::LastOwner)
        ));
    }

    #[test]
    fn owner_can_be_transferred() {
        let mut project = project();
        let first = project.members[0].account_id;
        let second = Uuid::now_v7();
        project.add_member(second, ProjectRole::Member).unwrap();
        project.set_member_role(second, ProjectRole::Owner).unwrap();
        project
            .set_member_role(first, ProjectRole::Maintainer)
            .unwrap();
        project.remove_member(first).unwrap();
        assert_eq!(project.role_of(second), Some(ProjectRole::Owner));
    }

    #[test]
    fn archived_project_is_read_only() {
        let mut project = project();
        project.archive().unwrap();
        assert!(matches!(
            project.add_member(Uuid::now_v7(), ProjectRole::Member),
            Err(ProjectError::Archived)
        ));
    }
}
