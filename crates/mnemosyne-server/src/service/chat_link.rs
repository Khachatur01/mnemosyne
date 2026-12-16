//! Linking a chat account (such as a Telegram user) to the owner.
//!
//! The owner asks for a one-time code ([`create_link_code`]), types it to a
//! chat bot, and the bot redeems it ([`redeem_link_code`]) for the owner
//! token, so that it answers that chat. Unlinking is the bot's business: it
//! forgets the chat.
//!
//! [`create_link_code`]: MnemosyneService::create_link_code
//! [`redeem_link_code`]: MnemosyneService::redeem_link_code

use std::time::{Duration, Instant};

use chrono::Utc;
use mnemosyne_notify::NewLinkCode;
use sha2::{Digest, Sha256};

use super::MnemosyneService;
use crate::api_types::{LinkCode, LinkCodeView, LinkedAccountView, RedeemLinkCodeRequest};
use crate::error::ServerError;

const LINK_CODE_LIFETIME_MINUTES: i64 = 15;
/// Wrong codes tolerated per window, whoever sends them, before redemption
/// pauses: a 60-bit code cannot be guessed at this rate.
const MAX_FAILED_REDEMPTIONS: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(600);

fn code_hash(code: &LinkCode) -> String {
    Sha256::digest(code.digits().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl MnemosyneService {
    /// A one-time code to link a chat account with.
    pub async fn create_link_code(
        &self,
        raw_token: Option<&str>,
    ) -> Result<LinkCodeView, ServerError> {
        self.authenticate(raw_token)?;
        let store = self.link_store()?;
        let code = LinkCode::generate()
            .map_err(|error| ServerError::Config(format!("no randomness for a code: {error}")))?;
        let expires_at = Utc::now() + chrono::Duration::minutes(LINK_CODE_LIFETIME_MINUTES);
        store
            .create_link_code(&NewLinkCode {
                code_hash: code_hash(&code),
                expires_at,
            })
            .await?;
        Ok(LinkCodeView { code, expires_at })
    }

    /// Exchanges a link code for the owner token. Needs no token: the code
    /// is the credential. Wrong codes are counted, and too many in a short
    /// while pause redemption for everyone.
    pub async fn redeem_link_code(
        &self,
        request: RedeemLinkCodeRequest,
    ) -> Result<LinkedAccountView, ServerError> {
        let store = self.link_store()?;
        self.ensure_redemption_not_paused()?;
        if !store
            .redeem_link_code(&code_hash(&request.code), Utc::now())
            .await?
        {
            self.note_failed_redemption();
            return Err(ServerError::NotFound(
                "unknown, used or expired link code".to_owned(),
            ));
        }
        eprintln!(
            "linked a chat{}",
            request
                .label
                .map(|label| format!(": {label}"))
                .unwrap_or_default()
        );
        let token = std::fs::read_to_string(&self.paths.admin_token).map_err(|error| {
            ServerError::Config(format!("cannot read the owner token: {error}"))
        })?;
        Ok(LinkedAccountView {
            token: token.trim().to_owned(),
        })
    }

    fn link_store(
        &self,
    ) -> Result<std::sync::Arc<dyn mnemosyne_notify::NotifyStorage>, ServerError> {
        self.notify_store.clone().ok_or_else(|| {
            ServerError::NotConfigured("linking a chat needs a notify database".to_owned())
        })
    }

    fn ensure_redemption_not_paused(&self) -> Result<(), ServerError> {
        let mut failures = self.link_failures.lock().expect("link failures lock");
        failures.retain(|at| at.elapsed() < FAILURE_WINDOW);
        if failures.len() >= MAX_FAILED_REDEMPTIONS {
            return Err(ServerError::TooManyAttempts(
                "too many wrong link codes; wait a few minutes".to_owned(),
            ));
        }
        Ok(())
    }

    fn note_failed_redemption(&self) {
        self.link_failures
            .lock()
            .expect("link failures lock")
            .push(Instant::now());
    }
}
