//! Account creation, updates and the console's account forms.

use super::parse::*;
use super::text::*;

use foundry_app::{CreateAccount, UpdateAccount};
use foundry_domain::{AccountKind, AccountRole, AccountStatus};
use serde::Deserialize;
// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateAccountRequest {
    pub handle: String,
    pub display_name: String,
    #[serde(default)]
    pub kind: AccountKind,
    #[serde(default)]
    pub role: AccountRole,
    #[serde(default)]
    pub email: Option<String>,
    pub password: String,
}

impl CreateAccountRequest {
    pub fn into_command(self) -> CreateAccount {
        CreateAccount {
            handle: self.handle,
            display_name: self.display_name,
            kind: self.kind,
            role: self.role,
            email: self.email,
            password: self.password,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateAccountRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub email: Option<Option<String>>,
    #[serde(default)]
    pub role: Option<AccountRole>,
    #[serde(default)]
    pub status: Option<AccountStatus>,
    #[serde(default)]
    pub new_password: Option<String>,
}

impl UpdateAccountRequest {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateAccount {
        UpdateAccount {
            id,
            display_name: self.display_name,
            email: self.email,
            role: self.role,
            status: self.status,
            new_password: self.new_password,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct NewAccountForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub password: String,
}

impl NewAccountForm {
    pub fn into_command(self) -> CreateAccount {
        CreateAccount {
            handle: self.handle.trim().to_string(),
            display_name: self.display_name.trim().to_string(),
            kind: parse_account_kind(&self.kind),
            role: parse_account_role(&self.role),
            email: optional_text(&self.email),
            password: self.password,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AccountUpdateForm {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub new_password: String,
}

impl AccountUpdateForm {
    pub fn into_command(self, id: uuid::Uuid) -> UpdateAccount {
        UpdateAccount {
            id,
            display_name: (!self.display_name.trim().is_empty())
                .then(|| self.display_name.trim().to_string()),
            email: Some(optional_text(&self.email)),
            role: Some(parse_account_role(&self.role)),
            status: Some(parse_account_status(&self.status)),
            new_password: optional_text(&self.new_password),
        }
    }
}
