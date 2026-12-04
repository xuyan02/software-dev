//! GitHub App credential broker.
//!
//! The App private key lives only in this process. Agents receive short-lived
//! installation tokens scoped to one repository.

use foundry_shared::Config;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use time::OffsetDateTime;

#[derive(Debug, Clone, Serialize)]
pub struct GitCredential {
    /// HTTPS clone URL without credentials.
    pub url: String,
    /// Username used by the credential helper.
    pub username: String,
    pub token: String,
    pub expires_at: Option<String>,
}

pub struct GitHubApp {
    app_id: u64,
    api_base: String,
    key: EncodingKey,
    client: reqwest::Client,
    /// Installation ids and installation tokens, keyed by `owner/repo`.
    ///
    /// Both are cacheable because neither depends on the caller: an installation id only
    /// changes when the App is reinstalled, and a token is valid until GitHub says it is
    /// not. Without the cache every credential request - one per agent task start, plus one
    /// per delivery - cost two GitHub round trips, and a project with N agents spent 2N
    /// calls on start-up. That is also the traffic that trips the App's installation-token
    /// rate limit, after which `send_retry` used to retry on a fixed 500 ms/1000 ms schedule
    /// and press the limit harder.
    cache: Mutex<GitHubCache>,
}

#[derive(Default)]
struct GitHubCache {
    installations: HashMap<String, u64>,
    tokens: HashMap<String, CachedToken>,
}

struct CachedToken {
    credential: GitCredential,
    /// Stop reusing the token early enough that a lease handed out at the last moment
    /// still has time left when the agent starts using it.
    fresh_until: OffsetDateTime,
}

#[derive(Debug, Serialize)]
struct Claims {
    iat: u64,
    exp: u64,
    iss: u64,
}

#[derive(Debug, Deserialize)]
struct Installation {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct AccessToken {
    token: String,
    expires_at: Option<String>,
}

impl GitHubApp {
    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    pub fn from_config(config: &Config) -> Result<Option<Self>, String> {
        let (Some(app_id), Some(path)) = (
            config.github_app_id,
            config.github_app_private_key_file.as_deref(),
        ) else {
            return Ok(None);
        };
        let pem = std::fs::read(path)
            .map_err(|error| format!("read GitHub App private key {}: {error}", path.display()))?;
        let key = EncodingKey::from_rsa_pem(&pem)
            .map_err(|error| format!("parse GitHub App private key: {error}"))?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("build GitHub API client: {error}"))?;
        Ok(Some(Self {
            app_id,
            api_base: config.github_api_base.trim_end_matches('/').to_string(),
            key,
            client,
            cache: Mutex::new(GitHubCache::default()),
        }))
    }

    /// GitHub's API occasionally drops connections. Retry transport errors
    /// and transient server responses so one network hiccup does not fail an
    /// agent task before it starts.
    async fn send_retry(
        &self,
        request: reqwest::RequestBuilder,
        label: &str,
    ) -> Result<reqwest::Response, String> {
        let mut last = String::new();
        for attempt in 0..3 {
            let Some(request) = request.try_clone() else {
                return Err(format!("{label}: request body cannot be retried"));
            };
            let retry_after = match request.send().await {
                Ok(response)
                    if response.status().is_server_error()
                        || response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS =>
                {
                    last = format!("HTTP {}", response.status());
                    // A rate-limited answer says when to come back; retrying before that
                    // spends the budget again and keeps the window closed. `Retry-After` is
                    // capped so a bad or hostile value cannot park the caller for minutes.
                    retry_after(response.headers())
                }
                Ok(response) => return Ok(response),
                Err(error) => {
                    last = error.to_string();
                    None
                }
            };
            if attempt < 2 {
                let delay = retry_after
                    .unwrap_or_else(|| Duration::from_millis(500 * (attempt as u64 + 1)));
                tokio::time::sleep(delay).await;
            }
        }
        Err(format!("{label}: {last}"))
    }

    pub async fn token_for_repo(&self, repo_url: &str) -> Result<GitCredential, String> {
        let coordinates = repo_coordinates(repo_url)?;
        let key = format!("{}/{}", coordinates.owner, coordinates.repo);
        if let Some(credential) = self.cached_token(&key) {
            return Ok(credential);
        }
        let jwt = self.jwt()?;
        let installation_id = match self.cached_installation(&key) {
            Some(id) => id,
            None => {
                let id = self.installation_id(&coordinates, &jwt).await?;
                // The lock is only ever held for a map write; it is never held across an
                // `await`, so concurrent credential requests still run their HTTP calls in
                // parallel and share one cached value each.
                self.cache
                    .lock()
                    .expect("GitHub cache lock")
                    .installations
                    .insert(key.clone(), id);
                id
            }
        };
        let credential = self
            .access_token(&coordinates, installation_id, &jwt)
            .await?;
        Ok(credential)
    }

    fn cached_token(&self, key: &str) -> Option<GitCredential> {
        let now = OffsetDateTime::now_utc();
        let mut cache = self.cache.lock().expect("GitHub cache lock");
        match cache.tokens.get(key) {
            Some(cached) if cached.fresh_until > now => Some(cached.credential.clone()),
            Some(_) => {
                cache.tokens.remove(key);
                None
            }
            None => None,
        }
    }

    fn cached_installation(&self, key: &str) -> Option<u64> {
        self.cache
            .lock()
            .expect("GitHub cache lock")
            .installations
            .get(key)
            .copied()
    }

    /// Ask which installation of this App covers the repository. The answer changes only
    /// when the App is installed or removed, so it is cached by `token_for_repo`.
    async fn installation_id(
        &self,
        coordinates: &RepoCoordinates,
        jwt: &str,
    ) -> Result<u64, String> {
        let request = self
            .client
            .get(format!(
                "{}/repos/{}/{}/installation",
                self.api_base, coordinates.owner, coordinates.repo
            ))
            .header("Authorization", format!("Bearer {jwt}"))
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "foundry-control-plane");
        let installation = self
            .send_retry(request, "GitHub installation lookup")
            .await?;
        if !installation.status().is_success() {
            return Err(format!(
                "GitHub App is not installed for {}/{}: {}",
                coordinates.owner,
                coordinates.repo,
                installation.status()
            ));
        }
        let installation: Installation = installation
            .json()
            .await
            .map_err(|error| format!("GitHub installation response: {error}"))?;
        Ok(installation.id)
    }

    /// Mint (and cache) an installation token for one repository.
    async fn access_token(
        &self,
        coordinates: &RepoCoordinates,
        installation_id: u64,
        jwt: &str,
    ) -> Result<GitCredential, String> {
        let request = self
            .client
            .post(format!(
                "{}/app/installations/{installation_id}/access_tokens",
                self.api_base
            ))
            .header("Authorization", format!("Bearer {jwt}"))
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "foundry-control-plane")
            .json(&serde_json::json!({ "repositories": [coordinates.repo] }));
        let response = self.send_retry(request, "GitHub access token").await?;
        if !response.status().is_success() {
            return Err(format!(
                "GitHub access token request failed: {}",
                response.status()
            ));
        }
        let token: AccessToken = response
            .json()
            .await
            .map_err(|error| format!("GitHub access token response: {error}"))?;
        let credential = GitCredential {
            url: format!(
                "https://{}/{}/{}.git",
                coordinates.host, coordinates.owner, coordinates.repo
            ),
            username: "x-access-token".to_string(),
            token: token.token,
            expires_at: token.expires_at.clone(),
        };
        let fresh_until = token_expiry(token.expires_at.as_deref());
        self.cache.lock().expect("GitHub cache lock").tokens.insert(
            format!("{}/{}", coordinates.owner, coordinates.repo),
            CachedToken {
                credential: credential.clone(),
                fresh_until,
            },
        );
        Ok(credential)
    }

    fn jwt(&self) -> Result<String, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs();
        encode(
            &Header::new(Algorithm::RS256),
            &Claims {
                iat: now.saturating_sub(60),
                exp: now + 540,
                iss: self.app_id,
            },
            &self.key,
        )
        .map_err(|error| format!("sign GitHub App JWT: {error}"))
    }
}

/// When a freshly minted installation token stops being reusable.
///
/// GitHub's installation tokens live one hour. The token is reused until
/// `expires_at` minus five minutes, so a lease handed to an agent just before the cutoff
/// still has most of an hour left; a response without a parsable `expires_at` (or one in
/// the past) falls back to the documented hour minus the same margin, which is the shortest
/// reuse this can safely assume.
fn token_expiry(expires_at: Option<&str>) -> OffsetDateTime {
    const MARGIN: time::Duration = time::Duration::minutes(5);
    let now = OffsetDateTime::now_utc();
    let fallback = now + time::Duration::hours(1) - MARGIN;
    let Some(expires_at) = expires_at else {
        return fallback;
    };
    let Ok(parsed) =
        OffsetDateTime::parse(expires_at, &time::format_description::well_known::Rfc3339)
    else {
        return fallback;
    };
    // Hand the token out only while it has the margin left; an already-expired one is
    // cached with a cutoff in the past, so the next request mints a new one.
    (parsed - MARGIN).max(now)
}

/// How long to wait before retrying, from `Retry-After`.
///
/// Only the delay-seconds form is read: GitHub sends that, and the HTTP-date form would
/// need the system clock compared against a server clock. The value is capped so a large
/// number cannot stall a task's start-up behind a single header.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
    let seconds: u64 = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER))
}

#[derive(Debug, PartialEq, Eq)]
struct RepoCoordinates {
    host: String,
    owner: String,
    repo: String,
}

fn repo_coordinates(url: &str) -> Result<RepoCoordinates, String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let (host, path) = if let Some(rest) = url.strip_prefix("git@") {
        let (host, path) = rest
            .split_once(':')
            .ok_or_else(|| format!("invalid git URL: {url}"))?;
        (host.to_string(), path.to_string())
    } else if let Some(rest) = url.split_once("://").map(|(_, rest)| rest) {
        let rest = rest.split_once('@').map(|(_, rest)| rest).unwrap_or(rest);
        let (host, path) = rest
            .split_once('/')
            .ok_or_else(|| format!("invalid git URL: {url}"))?;
        (host.to_string(), path.to_string())
    } else {
        return Err(format!("unsupported git URL: {url}"));
    };
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    let owner = parts
        .next()
        .ok_or_else(|| format!("missing owner: {url}"))?;
    let repo = parts
        .next()
        .ok_or_else(|| format!("missing repository: {url}"))?;
    Ok(RepoCoordinates {
        host,
        owner: owner.to_string(),
        repo: repo.to_string(),
    })
}

#[allow(dead_code)]
fn key_exists(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_https_and_ssh_repository_urls() {
        assert_eq!(
            repo_coordinates("https://github.com/xuyan02/software-dev.git").unwrap(),
            RepoCoordinates {
                host: "github.com".into(),
                owner: "xuyan02".into(),
                repo: "software-dev".into(),
            }
        );
        assert_eq!(
            repo_coordinates("git@github.com:xuyan02/software-dev.git").unwrap(),
            RepoCoordinates {
                host: "github.com".into(),
                owner: "xuyan02".into(),
                repo: "software-dev".into(),
            }
        );
        assert_eq!(
            repo_coordinates("https://git.example.com/team/repo").unwrap(),
            RepoCoordinates {
                host: "git.example.com".into(),
                owner: "team".into(),
                repo: "repo".into(),
            }
        );
    }

    #[test]
    fn a_token_is_reused_until_shortly_before_it_expires() {
        let now = OffsetDateTime::now_utc();
        let in_one_hour = (now + time::Duration::hours(1))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let fresh_until = token_expiry(Some(&in_one_hour));
        assert!(fresh_until > now + time::Duration::minutes(50));
        assert!(fresh_until < now + time::Duration::minutes(56));

        // No `expires_at`, an unparsable one, and one already in the past all keep the
        // cache usable but short-lived rather than caching a dead token.
        for fallback in [
            token_expiry(None),
            token_expiry(Some("not a timestamp")),
            token_expiry(Some("2001-01-01T00:00:00Z")),
        ] {
            assert!(fallback >= now);
            assert!(fallback <= now + time::Duration::minutes(56));
        }
    }

    #[test]
    fn a_retry_after_is_read_and_capped() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert(reqwest::header::RETRY_AFTER, "2".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(2)));
        headers.insert(reqwest::header::RETRY_AFTER, "99999".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(30)));
        headers.insert(
            reqwest::header::RETRY_AFTER,
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), None);
    }
}
