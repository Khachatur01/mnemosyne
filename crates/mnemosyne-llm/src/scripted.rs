use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::error::LlmError;
use crate::model::{
    ChatModel, ChatRequest, ChatResponse, ConversationReply, ConversationRequest, LlmFuture,
    ToolCall,
};

/// A chat model that returns pre-written answers in order and records every
/// request, for tests and offline development.
pub struct ScriptedChatModel {
    name: String,
    answers: Mutex<VecDeque<String>>,
    requests: Mutex<Vec<ChatRequest>>,
    turns: Mutex<VecDeque<(String, Vec<ToolCall>)>>,
    conversations: Mutex<Vec<ConversationRequest>>,
}

impl ScriptedChatModel {
    pub fn new(name: impl Into<String>, answers: impl IntoIterator<Item = String>) -> Self {
        Self {
            name: name.into(),
            answers: Mutex::new(answers.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
            turns: Mutex::new(VecDeque::new()),
            conversations: Mutex::new(Vec::new()),
        }
    }

    /// Scripts the next conversation turn: its text and the tools it calls.
    pub fn push_turn(&self, text: impl Into<String>, tool_calls: Vec<ToolCall>) {
        self.turns
            .lock()
            .expect("turns lock poisoned")
            .push_back((text.into(), tool_calls));
    }

    /// Every conversation request so far, in order.
    pub fn conversations(&self) -> Vec<ConversationRequest> {
        self.conversations
            .lock()
            .expect("conversations lock poisoned")
            .clone()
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

    fn converse<'a>(
        &'a self,
        request: &'a ConversationRequest,
    ) -> LlmFuture<'a, ConversationReply> {
        Box::pin(async move {
            self.conversations
                .lock()
                .expect("conversations lock poisoned")
                .push(request.clone());
            let (text, tool_calls) = self
                .turns
                .lock()
                .expect("turns lock poisoned")
                .pop_front()
                .ok_or_else(|| LlmError::Transport {
                    provider: self.name.clone(),
                    message: "no scripted turn left".to_owned(),
                })?;
            Ok(ConversationReply {
                text,
                tool_calls,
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

/// A transcriber that returns pre-written transcripts in order and records
/// what it was given, for tests.
#[derive(Default)]
pub struct ScriptedTranscriber {
    transcripts: Mutex<VecDeque<String>>,
    heard: Mutex<Vec<crate::model::AudioInput>>,
}

impl ScriptedTranscriber {
    pub fn push_transcript(&self, text: impl Into<String>) {
        self.transcripts
            .lock()
            .expect("transcripts lock")
            .push_back(text.into());
    }

    /// The audio given so far.
    pub fn heard(&self) -> Vec<crate::model::AudioInput> {
        self.heard.lock().expect("heard lock").clone()
    }
}

impl crate::model::TranscriptionModel for ScriptedTranscriber {
    fn describe(&self) -> String {
        "scripted/transcriber".to_owned()
    }

    fn transcribe<'a>(
        &'a self,
        audio: &'a crate::model::AudioInput,
    ) -> crate::model::LlmFuture<'a, crate::model::Transcript> {
        Box::pin(async move {
            self.heard.lock().expect("heard lock").push(audio.clone());
            let text = self
                .transcripts
                .lock()
                .expect("transcripts lock")
                .pop_front()
                .ok_or_else(|| LlmError::InvalidResponse {
                    provider: "scripted".to_owned(),
                    message: "no transcript left".to_owned(),
                })?;
            Ok(crate::model::Transcript {
                text,
                provider: "scripted".to_owned(),
                model: "transcriber".to_owned(),
            })
        })
    }
}
