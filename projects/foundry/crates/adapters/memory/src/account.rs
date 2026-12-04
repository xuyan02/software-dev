//! `AccountRepository` for `InMemoryStore`.

use crate::InMemoryStore;
use foundry_app::{AccountFilter, AccountRepository, RepoError};
use foundry_domain::Account;
use uuid::Uuid;

#[async_trait::async_trait]
impl AccountRepository for InMemoryStore {
    async fn insert(&self, account: &Account) -> Result<(), RepoError> {
        let mut accounts = self.accounts.write().expect("lock poisoned");
        if accounts.contains_key(&account.id) {
            return Err(RepoError::Duplicate(format!("account id {}", account.id)));
        }
        if accounts
            .values()
            .any(|stored| stored.handle.eq_ignore_ascii_case(&account.handle))
        {
            return Err(RepoError::Duplicate(format!(
                "account handle {}",
                account.handle
            )));
        }
        accounts.insert(account.id, account.clone());
        Ok(())
    }

    async fn save(&self, account: &Account, expected_version: u32) -> Result<(), RepoError> {
        let mut accounts = self.accounts.write().expect("lock poisoned");
        if accounts
            .values()
            .any(|stored| stored.id != account.id && stored.handle == account.handle)
        {
            return Err(RepoError::Duplicate(format!(
                "account handle {}",
                account.handle
            )));
        }
        let stored = accounts.get(&account.id).ok_or(RepoError::NotFound)?;
        if stored.version != expected_version {
            return Err(RepoError::Conflict {
                expected: expected_version,
                actual: stored.version,
            });
        }
        accounts.insert(account.id, account.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<Account>, RepoError> {
        Ok(self
            .accounts
            .read()
            .expect("lock poisoned")
            .get(&id)
            .cloned())
    }

    async fn get_by_handle(&self, handle: &str) -> Result<Option<Account>, RepoError> {
        let handle = handle.trim().to_lowercase();
        Ok(self
            .accounts
            .read()
            .expect("lock poisoned")
            .values()
            .find(|account| account.handle == handle)
            .cloned())
    }

    async fn list(&self, filter: AccountFilter) -> Result<Vec<Account>, RepoError> {
        let accounts = self.accounts.read().expect("lock poisoned");
        let mut result: Vec<Account> = accounts
            .values()
            .filter(|account| {
                filter.kind.is_none_or(|kind| account.kind == kind)
                    && filter.status.is_none_or(|status| account.status == status)
                    && filter.text.as_ref().is_none_or(|text| {
                        let needle = text.to_lowercase();
                        account.handle.contains(&needle)
                            || account.display_name.to_lowercase().contains(&needle)
                    })
            })
            .cloned()
            .collect();
        result.sort_by(|a, b| a.handle.cmp(&b.handle));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryStore;
    use foundry_app::ProjectRepository;
    use foundry_domain::{Account, AccountKind, AccountRole, Project};

    #[tokio::test]
    async fn duplicate_handles_and_project_ids_are_rejected() {
        let store = InMemoryStore::new();
        let first = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        AccountRepository::insert(&store, &first).await.unwrap();

        let duplicate = Account::new(
            "Alice",
            "Another Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        assert!(matches!(
            AccountRepository::insert(&store, &duplicate).await,
            Err(RepoError::Duplicate(_))
        ));

        let project =
            Project::new("Foundry", None, "git@example.com:test/repo.git", first.id).unwrap();
        ProjectRepository::insert(&store, &project).await.unwrap();
        let duplicate_project = project.clone();
        assert!(matches!(
            ProjectRepository::insert(&store, &duplicate_project).await,
            Err(RepoError::Duplicate(_))
        ));
    }
}
