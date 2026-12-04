//! `SessionRepository` for `InMemoryStore`, including the `token_hash` index.

use crate::InMemoryStore;
use foundry_app::{RepoError, SessionRepository};
use foundry_domain::Session;

#[async_trait::async_trait]
impl SessionRepository for InMemoryStore {
    async fn insert(&self, session: &Session) -> Result<(), RepoError> {
        // `sessions` -> `session_tokens` is the order every path here takes them in.
        let mut sessions = self.sessions.write().expect("lock poisoned");
        if sessions.contains_key(&session.id) {
            return Err(RepoError::Duplicate(format!("session id {}", session.id)));
        }
        let mut tokens = self.session_tokens.write().expect("lock poisoned");
        if tokens.contains_key(&session.token_hash) {
            return Err(RepoError::Duplicate(format!(
                "session token {}",
                session.token_hash
            )));
        }
        tokens.insert(session.token_hash.clone(), session.id);
        sessions.insert(session.id, session.clone());
        Ok(())
    }

    async fn get_by_token_hash(&self, token_hash: &str) -> Result<Option<Session>, RepoError> {
        let sessions = self.sessions.read().expect("lock poisoned");
        let tokens = self.session_tokens.read().expect("lock poisoned");
        let Some(id) = tokens.get(token_hash) else {
            return Ok(None);
        };
        Ok(sessions.get(id).cloned())
    }

    async fn save(&self, session: &Session) -> Result<(), RepoError> {
        let mut sessions = self.sessions.write().expect("lock poisoned");
        let Some(stored) = sessions.get(&session.id) else {
            return Err(RepoError::NotFound);
        };
        let previous_token = stored.token_hash.clone();
        if previous_token != session.token_hash {
            let mut tokens = self.session_tokens.write().expect("lock poisoned");
            if tokens
                .get(&session.token_hash)
                .is_some_and(|id| *id != session.id)
            {
                return Err(RepoError::Duplicate(format!(
                    "session token {}",
                    session.token_hash
                )));
            }
            if tokens.get(&previous_token) == Some(&session.id) {
                tokens.remove(&previous_token);
            }
            tokens.insert(session.token_hash.clone(), session.id);
        }
        sessions.insert(session.id, session.clone());
        Ok(())
    }
}
