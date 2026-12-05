//! A deterministic model gateway for graph and node tests.

use super::message::{LlmMessage, Usage};
use super::model::{LlmRequest, LlmResponse, ModelError, ModelGateway};
use async_trait::async_trait;
use std::cell::RefCell;
use std::collections::VecDeque;

/// Returns a pre-recorded sequence of responses.
///
/// An exhausted queue is an error rather than a repeated answer: a node that
/// makes one request too many should fail the test, not silently pass.
#[derive(Default)]
pub struct ScriptedModel {
    responses: RefCell<VecDeque<Result<LlmResponse, ModelError>>>,
}

impl ScriptedModel {
    pub fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: RefCell::new(responses.into_iter().map(Ok).collect()),
        }
    }

    pub fn with_errors(mut self, errors: Vec<ModelError>) -> Self {
        self.responses.get_mut().extend(errors.into_iter().map(Err));
        self
    }

    pub fn push(&self, response: LlmResponse) {
        self.responses.borrow_mut().push_back(Ok(response));
    }

    pub fn remaining(&self) -> usize {
        self.responses.borrow().len()
    }

    /// A final answer carrying JSON content.
    pub fn answer(content: impl Into<String>) -> LlmResponse {
        LlmResponse {
            message: LlmMessage::assistant(content, Vec::new()),
            usage: Usage::default(),
        }
    }
}

#[async_trait(?Send)]
impl ModelGateway for ScriptedModel {
    async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, ModelError> {
        self.responses
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| ModelError::Backend("scripted model has no responses left".to_owned()))?
    }
}
