use crate::auth::hash_password_off_thread;
use crate::commands::{CreateAccount, UpdateAccount};
use crate::error::{RepoError, ServiceError};
use crate::ports::{AccountFilter, AccountRepository};
use foundry_domain::{Account, Actor, DomainEvent, DomainEventKind};
use std::sync::Arc;
use uuid::Uuid;

/// Account use cases.
///
/// The service writes no events itself: every account write takes the events it produces, so
/// the row and its `AccountCreated`/`AccountUpdated` event are stored by one repository call
/// (see `AccountRepository::insert`).
pub struct AccountService<A> {
    accounts: Arc<A>,
}

impl<A> AccountService<A>
where
    A: AccountRepository,
{
    pub fn new(accounts: Arc<A>) -> Self {
        Self { accounts }
    }

    pub async fn create(
        &self,
        actor: Actor,
        command: CreateAccount,
    ) -> Result<Account, ServiceError> {
        let admin = self.require_admin(&actor).await?;
        let password_hash = hash_password_off_thread(command.password.clone()).await?;
        let account = Account::new(
            command.handle,
            command.display_name,
            command.kind,
            command.role,
            command.email,
            Some(password_hash),
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;

        let event = self.event(DomainEventKind::AccountCreated, &account, admin.actor())?;
        self.accounts.insert(&account, &[event]).await?;
        Ok(account)
    }

    pub async fn update(
        &self,
        actor: Actor,
        command: UpdateAccount,
    ) -> Result<Account, ServiceError> {
        let admin = self.require_admin(&actor).await?;
        let mut account = self
            .accounts
            .get(command.id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", command.id))?;

        let password_hash = match command.new_password.clone() {
            Some(new_password) => Some(hash_password_off_thread(new_password).await?),
            None => None,
        };
        let previous_version = account.version;
        account
            .apply_update(
                command.display_name,
                command.email,
                command.role,
                command.status,
                password_hash,
            )
            .map_err(|error| ServiceError::Validation(error.to_string()))?;

        // "Another active administrator remains" is checked inside the write: reading the
        // count here and saving afterwards lets two administrators demote each other and
        // leave the platform without one, which no API call can repair.
        let event = self.event(DomainEventKind::AccountUpdated, &account, admin.actor())?;
        match self
            .accounts
            .save_keeping_an_active_admin(&account, previous_version, &[event])
            .await
        {
            Ok(()) => {}
            Err(RepoError::Invalid(message)) => return Err(ServiceError::Validation(message)),
            Err(error) => return Err(error.into()),
        }
        Ok(account)
    }

    pub async fn get(&self, actor: Actor, id: Uuid) -> Result<Account, ServiceError> {
        let viewer = self.require_actor(&actor).await?;
        if viewer.id != id && !viewer.is_admin() {
            return Err(ServiceError::Forbidden(
                "only admins can view other accounts".to_string(),
            ));
        }
        self.accounts
            .get(id)
            .await?
            .ok_or_else(|| ServiceError::not_found("account", id))
    }

    pub async fn list(
        &self,
        actor: Actor,
        filter: AccountFilter,
    ) -> Result<Vec<Account>, ServiceError> {
        self.require_admin(&actor).await?;
        Ok(self.accounts.list(filter).await?)
    }

    /// True while no accounts exist. The HTTP layer serves the first-run setup
    /// page in this state and blocks every other route until setup completes.
    pub async fn setup_required(&self) -> Result<bool, ServiceError> {
        Ok(self
            .accounts
            .list(AccountFilter::default())
            .await?
            .is_empty())
    }

    /// Creates the first administrator from the setup form.
    ///
    /// This is the only unauthenticated account write in the system and it is
    /// valid only while the account table is empty. Once any account exists it
    /// refuses, so it can never create or elevate accounts later. The emptiness
    /// check lives inside the insert: two setup requests that arrive together
    /// would otherwise both see an empty table and write an administrator each.
    pub async fn create_first_admin(
        &self,
        handle: &str,
        display_name: &str,
        password: &str,
    ) -> Result<Account, ServiceError> {
        let password_hash = hash_password_off_thread(password.to_string()).await?;
        let account = Account::new(
            handle,
            display_name,
            foundry_domain::AccountKind::Human,
            foundry_domain::AccountRole::Admin,
            None,
            Some(password_hash),
        )
        .map_err(|error| ServiceError::Validation(error.to_string()))?;
        let event = self.event(DomainEventKind::AccountCreated, &account, Actor::System)?;
        match self.accounts.insert_first_admin(&account, &[event]).await {
            Ok(()) => {}
            Err(RepoError::Duplicate(_)) => {
                return Err(ServiceError::Forbidden(
                    "setup is already complete".to_string(),
                ));
            }
            Err(error) => return Err(error.into()),
        }
        Ok(account)
    }

    /// Returns an active administrator when accounts already exist.
    pub async fn require_active_admin(&self) -> Result<Account, ServiceError> {
        let accounts = self.accounts.list(AccountFilter::default()).await?;
        accounts
            .into_iter()
            .find(|account| account.is_admin() && account.is_active())
            .ok_or_else(|| {
                ServiceError::Unauthorized(
                    "accounts exist but none is an active administrator; restore an \
                     administrator account before starting the service"
                        .to_string(),
                )
            })
    }

    async fn require_actor(&self, actor: &Actor) -> Result<Account, ServiceError> {
        let account = self
            .accounts
            .get_by_handle(actor.id())
            .await?
            .ok_or_else(|| ServiceError::Unauthorized("unknown account".to_string()))?;
        if !account.is_active() {
            return Err(ServiceError::Unauthorized(
                "account is suspended".to_string(),
            ));
        }
        Ok(account)
    }

    async fn require_admin(&self, actor: &Actor) -> Result<Account, ServiceError> {
        let account = self.require_actor(actor).await?;
        if !account.is_admin() {
            return Err(ServiceError::Forbidden("admin role required".to_string()));
        }
        Ok(account)
    }

    /// The event of an account write, built here and stored by the write itself.
    fn event(
        &self,
        kind: DomainEventKind,
        account: &Account,
        actor: Actor,
    ) -> Result<DomainEvent, ServiceError> {
        let payload = serde_json::to_value(account)
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        Ok(DomainEvent::new(kind, account.id, actor, payload))
    }
}

#[async_trait::async_trait]
pub trait AccountUseCases: Send + Sync {
    async fn create(&self, actor: Actor, command: CreateAccount) -> Result<Account, ServiceError>;
    async fn update(&self, actor: Actor, command: UpdateAccount) -> Result<Account, ServiceError>;
    async fn get(&self, actor: Actor, id: Uuid) -> Result<Account, ServiceError>;
    async fn list(&self, actor: Actor, filter: AccountFilter)
    -> Result<Vec<Account>, ServiceError>;
    async fn setup_required(&self) -> Result<bool, ServiceError>;
    async fn create_first_admin(
        &self,
        handle: &str,
        display_name: &str,
        password: &str,
    ) -> Result<Account, ServiceError>;
}

#[async_trait::async_trait]
impl<A> AccountUseCases for AccountService<A>
where
    A: AccountRepository,
{
    async fn create(&self, actor: Actor, command: CreateAccount) -> Result<Account, ServiceError> {
        AccountService::create(self, actor, command).await
    }

    async fn update(&self, actor: Actor, command: UpdateAccount) -> Result<Account, ServiceError> {
        AccountService::update(self, actor, command).await
    }

    async fn get(&self, actor: Actor, id: Uuid) -> Result<Account, ServiceError> {
        AccountService::get(self, actor, id).await
    }

    async fn list(
        &self,
        actor: Actor,
        filter: AccountFilter,
    ) -> Result<Vec<Account>, ServiceError> {
        AccountService::list(self, actor, filter).await
    }

    async fn setup_required(&self) -> Result<bool, ServiceError> {
        AccountService::setup_required(self).await
    }

    async fn create_first_admin(
        &self,
        handle: &str,
        display_name: &str,
        password: &str,
    ) -> Result<Account, ServiceError> {
        AccountService::create_first_admin(self, handle, display_name, password).await
    }
}
