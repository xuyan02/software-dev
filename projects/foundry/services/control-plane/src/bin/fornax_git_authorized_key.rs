//! `AuthorizedKeysCommand` for the Fornax Git SSH service.
//!
//! This is a separate binary because sshd executes it before authentication.
//! It reads the database URL from a root-owned, fornax-readable file and emits
//! an authorized_keys line for every active agent Git key. No authorized_keys
//! file is written or maintained by the control plane.

use sqlx::Row;
use sqlx::postgres::PgPoolOptions;

const DB_URL_FILE: &str = "/etc/fornax/git-db-url";
const FORCED_COMMAND: &str = "/usr/local/bin/fornax-git-ssh";

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("fornax-git-authorized-key: {error}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let repos_root = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("usage: fornax-git-authorized-key <repos-root>"))?;
    let database_url = std::fs::read_to_string(DB_URL_FILE)
        .map_err(|error| anyhow::anyhow!("read {DB_URL_FILE}: {error}"))?;
    let database_url = database_url.trim();
    if database_url.is_empty() {
        anyhow::bail!("{DB_URL_FILE} is empty");
    }

    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await?;
    let rows = sqlx::query(
        "select k.account_id, k.public_key \
         from agent_git_keys k \
         join accounts a on a.id = k.account_id and a.status = 'active' \
         where k.revoked_at is null \
         order by k.account_id",
    )
    .fetch_all(&pool)
    .await?;

    for row in rows {
        let account_id: uuid::Uuid = row.try_get("account_id")?;
        let public_key: String = row.try_get("public_key")?;
        println!(
            "restrict,command=\"{} {} {}\" {}",
            FORCED_COMMAND,
            quote(&repos_root),
            quote(&account_id.to_string()),
            public_key.trim()
        );
    }
    Ok(())
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
