use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::error::LlmError;
use crate::model::{ChatModel, ChatRequest, ChatResponse, LlmFuture};

/// A chat model that returns pre-written answers in order and records every
/// request, for tests and offline development.
pub struct ScriptedChatModel {
    name: String,
    answers: Mutex<VecDeque<String>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl ScriptedChatModel {
    pub fn new(name: impl Into<String>, answers: impl IntoIterator<Item = String>) -> Self {
        Self {
            name: name.into(),
            answers: Mutex::new(answers.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn push_answer(&self, answer: impl Into<String>) {
        self.answers
            .lock()
            .expect("answers lock poisoned")
            .push_back(answer.into());
    }

    pub fn requests(&self) -> Vec<ChatRequest> {
        self.requests
            .lock()
            .expect("requests lock poisoned")
            .clone()
    }
}

impl ChatModel for ScriptedChatModel {
    fn describe(&self) -> String {
        self.name.clone()
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(async move {
            self.requests
                .lock()
                .expect("requests lock poisoned")
                .push(request.clone());
            let answer = self
                .answers
                .lock()
                .expect("answers lock poisoned")
                .pop_front()
                .ok_or_else(|| LlmError::Transport {
                    provider: self.name.clone(),
                    message: "no scripted answer left".to_owned(),
                })?;
            Ok(ChatResponse {
                text: answer,
                provider: self.name.clone(),
                model: self.name.clone(),
            })
        })
    }
}

/// One chat model for tests that script extraction and the conflict judge
/// apart: conflict-check prompts go to `judge`, everything else to `reader`.
pub struct ScriptedReaderAndJudge {
    reader: Arc<dyn ChatModel>,
    judge: Arc<dyn ChatModel>,
}

impl ScriptedReaderAndJudge {
    pub fn new(reader: Arc<dyn ChatModel>, judge: Arc<dyn ChatModel>) -> Self {
        Self { reader, judge }
    }
}

impl ChatModel for ScriptedReaderAndJudge {
    fn describe(&self) -> String {
        self.reader.describe()
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        if crate::prompts::is_conflict_request(request) {
            self.judge.complete(request)
        } else {
            self.reader.complete(request)
        }
    }
}
