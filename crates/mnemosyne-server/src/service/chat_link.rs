//! Linking a chat account (such as a Telegram user) to a service user.
//!
//! The user asks for a one-time code with their own token ([`create_link_code`]),
//! types it to a chat bot, and the bot redeems it ([`redeem_link_code`]) for a
//! token of its own for that user. That token never has more access than the
//! token that asked for the code, and never `administer` or `manage_space`.
//! The bot can sign the link out again ([`unlink_chat`]), which revokes it.
//!
//! [`create_link_code`]: MnemosyneService::create_link_code
//! [`redeem_link_code`]: MnemosyneService::redeem_link_code
//! [`unlink_chat`]: MnemosyneService::unlink_chat

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use chrono::Utc;
use mnemosyne_core::SpaceId;
use mnemosyne_notify::NewLinkCode;
use mnemosyne_policy::{
    AuditOutcome, NewAuditEvent, NewToken, Operation, PrincipalKind, generate_token_secret,
    hash_token_secret,
};
use serde::{Deserialize, Serialize};

use super::MnemosyneService;
use crate::api_types::{
    LinkCode, LinkCodeView, LinkedAccountView, RedeemLinkCodeRequest, UnlinkView,
};
use crate::error::ServerError;

const LINK_CODE_LIFETIME_MINUTES: i64 = 15;
/// Wrong codes tolerated per window, whoever sends them, before redemption
/// pauses: a 60-bit code cannot be guessed at this rate.
const MAX_FAILED_REDEMPTIONS: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(600);

/// Marks tokens made by a link, so that only they can be signed out this way.
pub(crate) const CHAT_LINK_DESCRIPTION: &str = "chat link";

/// The operations a chat link may carry: everyday use, never administration.
fn chat_operations() -> BTreeSet<Operation> {
    BTreeSet::from([
        Operation::Search,
        Operation::Read,
        Operation::ListCommitments,
        Operation::WriteInbox,
        Operation::ReviewInbox,
        Operation::UpdateCommitment,
        Operation::ManageNotifications,
    ])
}

/// The access a link code grants, kept with the code.
#[derive(Debug, Serialize, Deserialize)]
struct LinkScope {
    operations: BTreeSet<Operation>,
    spaces: BTreeSet<SpaceId>,
    all_spaces: bool,
}

impl MnemosyneService {
    /// A one-time code for the caller to link a chat account with. Users only.
    pub async fn create_link_code(
        &self,
        raw_token: Option<&str>,
    ) -> Result<LinkCodeView, ServerError> {
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::ManageNotifications,
                None,
                Some("link-code"),
            )
            .await?;
        self.policy
            .authorize_personal(
                &authenticated,
                Operation::ManageNotifications,
                Some("link-code"),
            )
            .await?;
        let store = self.link_store()?;

        let scope = LinkScope {
            operations: authenticated
                .allowed_operations
                .intersection(&chat_operations())
                .copied()
                .collect(),
            spaces: authenticated.allowed_spaces.clone(),
            all_spaces: authenticated.all_spaces,
        };
        let code = LinkCode::generate()
            .map_err(|error| ServerError::Config(format!("no randomness for a code: {error}")))?;
        let expires_at = Utc::now() + chrono::Duration::minutes(LINK_CODE_LIFETIME_MINUTES);
        store
            .create_link_code(&NewLinkCode {
                code_hash: hash_token_secret(code.digits())?,
                principal_id: authenticated.principal.principal_id.clone(),
                scope_json: serde_json::to_string(&scope).expect("serializable LinkScope"),
                expires_at,
            })
            .await?;
        Ok(LinkCodeView { code, expires_at })
    }

    /// Exchanges a link code for a token of the user who made it. Needs no
    /// token: the code is the credential. Wrong codes are counted, and too
    /// many in a short while pause redemption for everyone.
    pub async fn redeem_link_code(
        &self,
        request: RedeemLinkCodeRequest,
    ) -> Result<LinkedAccountView, ServerError> {
        let store = self.link_store()?;
        self.ensure_redemption_not_paused()?;

        let code_hash = hash_token_secret(request.code.digits())?;
        let Some(redeemed) = store.redeem_link_code(&code_hash, Utc::now()).await? else {
            self.note_failed_redemption();
            return Err(ServerError::NotFound(
                "unknown, used or expired link code".to_owned(),
            ));
        };
        let scope: LinkScope = serde_json::from_str(&redeemed.scope_json)
            .map_err(|error| ServerError::Config(format!("corrupt link code scope: {error}")))?;
        let principal = self
            .policy
            .get_principal(&redeemed.principal_id)
            .await?
            .filter(|principal| principal.kind == PrincipalKind::User)
            .ok_or_else(|| ServerError::NotFound("the user of this code is gone".to_owned()))?;

        let secret = generate_token_secret()?;
        let token_id = format!("chat-{}-{}", principal.principal_id, &secret[4..12]);
        let description = match &request.label {
            Some(label) => format!("{CHAT_LINK_DESCRIPTION}: {label}"),
            None => CHAT_LINK_DESCRIPTION.to_owned(),
        };
        let token = NewToken::from_raw_secret(
            &token_id,
            &secret,
            &principal.principal_id,
            scope.spaces,
            scope.operations.clone(),
        )?
        .with_all_spaces(scope.all_spaces)
        .with_description(description);
        self.policy.issue_token(&token).await?;
        self.record_link_audit(&token_id, &principal.principal_id, "link code redeemed")
            .await?;
        Ok(LinkedAccountView {
            principal,
            token_id,
            token: secret,
            operations: scope.operations,
        })
    }

    /// Revokes the calling token, if a chat link made it: the chat bot's way
    /// of unlinking. Other tokens are revoked through administration.
    pub async fn unlink_chat(&self, raw_token: Option<&str>) -> Result<UnlinkView, ServerError> {
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::ManageNotifications,
                None,
                Some("unlink"),
            )
            .await?;
        let made_by_link = self
            .policy
            .get_token_metadata(&authenticated.token_id)
            .await?
            .and_then(|metadata| metadata.description)
            .is_some_and(|description| description.starts_with(CHAT_LINK_DESCRIPTION));
        if !made_by_link {
            return Err(ServerError::Conflict(
                "this token was not made by linking a chat; an admin can revoke it".to_owned(),
            ));
        }
        self.policy.revoke_token(&authenticated.token_id).await?;
        self.record_link_audit(
            &authenticated.token_id,
            &authenticated.principal.principal_id,
            "chat unlinked",
        )
        .await?;
        Ok(UnlinkView {
            token_id: authenticated.token_id,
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

    async fn record_link_audit(
        &self,
        token_id: &str,
        principal_id: &str,
        what: &str,
    ) -> Result<(), ServerError> {
        self.policy
            .record_audit(&NewAuditEvent {
                token_id: Some(token_id.to_owned()),
                principal_id: Some(principal_id.to_owned()),
                space_id: None,
                operation: Operation::ManageNotifications,
                target_path: Some(what.to_owned()),
                outcome: AuditOutcome::Allowed,
                reason: None,
            })
            .await?;
        Ok(())
    }
}
