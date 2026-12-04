//! Deterministic model for tests and local demos.

use crate::{LlmRequest, LlmResponse, ModelError, ModelGateway};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::Mutex;

/// How many requests a [`ScriptedModel`] keeps for assertions.
///
/// A recorded request carries the whole message list and tool set, and a tool
/// loop re-sends a growing history on every round, so keeping every request is
/// unbounded growth in whatever process uses this model (a demo is long-lived,
/// and a failing assertion holds the whole set). The last rounds are the ones
/// an assertion is about; `request_count()` still reports the total.
pub const MAX_RECORDED_REQUESTS: usize = 16;

pub struct ScriptedModel {
    responses: Mutex<VecDeque<LlmResponse>>,
    requests: Mutex<VecDeque<LlmRequest>>,
    request_count: Mutex<usize>,
    context_window: Option<usize>,
}

impl ScriptedModel {
    pub fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(VecDeque::new()),
            request_count: Mutex::new(0),
            context_window: None,
        }
    }

    pub fn with_context_window(mut self, context_window: usize) -> Self {
        self.context_window = Some(context_window);
        self
    }

    /// The last [`MAX_RECORDED_REQUESTS`] requests, oldest first.
    pub fn requests(&self) -> Vec<LlmRequest> {
        self.requests
            .lock()
            .expect("lock poisoned")
            .iter()
            .cloned()
            .collect()
    }

    /// The most recent request, which is what most assertions are about.
    pub fn last_request(&self) -> Option<LlmRequest> {
        self.requests.lock().expect("lock poisoned").back().cloned()
    }

    /// How many requests `complete` was called with, including the ones that
    /// are no longer recorded.
    pub fn request_count(&self) -> usize {
        *self.request_count.lock().expect("lock poisoned")
    }
}

#[async_trait]
impl ModelGateway for ScriptedModel {
    fn context_window(&self) -> Option<usize> {
        self.context_window
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, ModelError> {
        {
            *self.request_count.lock().expect("lock poisoned") += 1;
            let mut requests = self.requests.lock().expect("lock poisoned");
            requests.push_back(request);
            while requests.len() > MAX_RECORDED_REQUESTS {
                requests.pop_front();
            }
        }
        self.responses
            .lock()
            .expect("lock poisoned")
            .pop_front()
            .ok_or(ModelError::Exhausted)
    }
}
