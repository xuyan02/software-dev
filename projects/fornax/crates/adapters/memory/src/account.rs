//! `AccountRepository` for `InMemoryStore`.

use crate::InMemoryStore;
use fornax_app::{AccountFilter, AccountRepository, RepoError};
use fornax_domain::{Account, DomainEvent};
use uuid::Uuid;

#[async_trait::async_trait]
impl AccountRepository for InMemoryStore {
    async fn insert(&self, account: &Account, events: &[DomainEvent]) -> Result<(), RepoError> {
        // The row and its events are appended inside one write: the events go in only after
        // the row was accepted, so a refused insert (a duplicate handle, a duplicate id)
        // records nothing. The Postgres adapter does the same in one transaction.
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
        drop(accounts);
        self.append_write_events(events);
        Ok(())
    }

    async fn save_keeping_an_active_admin(
        &self,
        account: &Account,
        expected_version: u32,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let mut accounts = self.accounts.write().expect("lock poisoned");
        // The handle is compared exactly here while `insert` compares it
        // case-insensitively and `get_by_handle` lower-cases the needle: every handle is
        // stored lower-case and trimmed (`Account::new`), so for rows written through this
        // store the two comparisons name the same set. A save may take a handle the caller
        // assembled outside `Account::new`, and the exact comparison refuses only the row
        // that is literally the same string.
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
        // Only a demotion or suspension of an active administrator can break the
        // invariant; another write on an installation that has already lost its
        // administrators (a restored backup, a manual edit) must still go through.
        let was_active_admin = stored.is_admin() && stored.is_active();
        let stays_active_admin = account.is_admin() && account.is_active();
        let another_admin_remains = accounts
            .values()
            .any(|other| other.id != account.id && other.is_admin() && other.is_active());
        if was_active_admin && !stays_active_admin && !another_admin_remains {
            return Err(RepoError::Invalid(
                "cannot demote or suspend the last active admin".to_string(),
            ));
        }
        accounts.insert(account.id, account.clone());
        drop(accounts);
        self.append_write_events(events);
        Ok(())
    }

    async fn insert_first_admin(
        &self,
        account: &Account,
        events: &[DomainEvent],
    ) -> Result<(), RepoError> {
        let mut accounts = self.accounts.write().expect("lock poisoned");
        if !accounts.is_empty() {
            return Err(RepoError::Duplicate(
                "setup is already complete".to_string(),
            ));
        }
        accounts.insert(account.id, account.clone());
        drop(accounts);
        self.append_write_events(events);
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

    async fn get_many(&self, ids: &[Uuid]) -> Result<Vec<Account>, RepoError> {
        let accounts = self.accounts.read().expect("lock poisoned");
        Ok(ids
            .iter()
            .filter_map(|id| accounts.get(id).cloned())
            .collect())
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
    use fornax_domain::{Account, AccountKind, AccountRole};

    #[tokio::test]
    async fn a_write_records_the_events_it_was_given_and_a_refused_write_records_none() {
        let store = InMemoryStore::new();
        let account = Account::new(
            "alice",
            "Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let event = fornax_domain::DomainEvent::new(
            fornax_domain::DomainEventKind::AccountCreated,
            account.id,
            fornax_domain::Actor::System,
            serde_json::json!({ "handle": "alice" }),
        );
        AccountRepository::insert(&store, &account, std::slice::from_ref(&event))
            .await
            .unwrap();
        let recorded = store.write_events();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].id, event.id);
        assert_eq!(recorded[0].aggregate_id, account.id);

        let duplicate = Account::new(
            "alice",
            "Another Alice",
            AccountKind::Human,
            AccountRole::Member,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        let refused = fornax_domain::DomainEvent::new(
            fornax_domain::DomainEventKind::AccountCreated,
            duplicate.id,
            fornax_domain::Actor::System,
            serde_json::json!({ "handle": "another-alice" }),
        );
        assert!(
            AccountRepository::insert(&store, &duplicate, &[refused])
                .await
                .is_err()
        );
        assert_eq!(
            store.write_events().len(),
            1,
            "a refused write must not record its event"
        );
    }

    #[tokio::test]
    async fn a_duplicate_handle_is_rejected() {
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
        AccountRepository::insert(&store, &first, &[])
            .await
            .unwrap();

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
            AccountRepository::insert(&store, &duplicate, &[]).await,
            Err(RepoError::Duplicate(_))
        ));
    }

    #[tokio::test]
    async fn the_last_active_admin_cannot_be_demoted_and_setup_runs_once() {
        let store = InMemoryStore::new();
        let admin = Account::new(
            "admin",
            "Administrator",
            AccountKind::Human,
            AccountRole::Admin,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        AccountRepository::insert_first_admin(&store, &admin, &[])
            .await
            .unwrap();
        let second = Account::new(
            "second",
            "Second",
            AccountKind::Human,
            AccountRole::Admin,
            None,
            Some("hash".to_string()),
        )
        .unwrap();
        assert!(
            matches!(
                AccountRepository::insert_first_admin(&store, &second, &[]).await,
                Err(RepoError::Duplicate(_))
            ),
            "setup must refuse once an account exists"
        );
        AccountRepository::insert(&store, &second, &[])
            .await
            .unwrap();

        // Demoting one of two administrators is allowed.
        let mut demoted = admin.clone();
        demoted.role = AccountRole::Member;
        demoted.version += 1;
        AccountRepository::save_keeping_an_active_admin(&store, &demoted, admin.version, &[])
            .await
            .unwrap();

        // The remaining active administrator is the last one, so the write is refused and
        // the stored row still says `admin` (not a half-applied demotion).
        let mut last = second.clone();
        last.role = AccountRole::Member;
        last.version += 1;
        assert!(matches!(
            AccountRepository::save_keeping_an_active_admin(&store, &last, second.version, &[])
                .await,
            Err(RepoError::Invalid(_))
        ));
        let stored = AccountRepository::get(&store, second.id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.is_admin());

        // A write that does not touch the role still goes through, so an installation that
        // already has no administrator can be repaired by editing a normal account.
        let mut renamed = demoted.clone();
        renamed.display_name = "Renamed".to_string();
        renamed.version += 1;
        AccountRepository::save_keeping_an_active_admin(&store, &renamed, demoted.version, &[])
            .await
            .unwrap();
    }
}
