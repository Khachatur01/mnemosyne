use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::{
    ChannelName, ClaimAttribution, EntryType, EntryTypeName, Line, SpaceId, Text,
};
use mnemosyne_ingest::{DuplicateReason, IngestReport, SourceFormat};
use mnemosyne_notify::{DeliveryTime, LeadDays, NotificationPreference, ReminderRecord};
use mnemosyne_policy::{Operation, Principal, SpaceRole};
use mnemosyne_store::EntryPath;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paging::{Page, PageInfo, PageOffset, PageSize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: String,
    pub error: String,
}

/// The page size of lists whose request does not name one; search uses its own.
pub const DEFAULT_PAGE_SIZE: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub spaces: Vec<SpaceId>,
    #[serde(default)]
    pub entry_types: Vec<EntryTypeName>,
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHitView {
    pub space_id: SpaceId,
    pub path: String,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub spaces_searched: Vec<SpaceId>,
    pub hits: Vec<SearchHitView>,
    pub page: PageInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryView {
    pub space_id: SpaceId,
    pub path: String,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub author: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub sources: Vec<String>,
    pub extra: BTreeMap<String, Value>,
    pub body: String,
    /// Entries this one links to, as `space/path`; links into spaces the
    /// reader cannot read are left out.
    pub outgoing_links: Vec<String>,
    /// Entries linking here, as `space/path.md`, from spaces the reader can read.
    pub backlinks: Vec<String>,
    /// Each link target as written in `body`, with where it leads
    /// (`space/path.md`), or `null` when it leads into a space the reader
    /// cannot read: then it shows as text, not as a link.
    #[serde(default)]
    pub links: BTreeMap<String, Option<String>>,
}

/// Frontmatter keys the service sets itself; `extra` may not touch them.
pub const SERVICE_KEYS: [&str; 20] = [
    "type",
    "title",
    "status",
    "stale_after",
    "sources",
    "author",
    "attribution",
    "due",
    "assignee",
    "completed",
    "x-target-path",
    "reviewed_by",
    "quotes",
    "speaker",
    "confidence",
    "extracted_by",
    "conflicts_with",
    "contested_by",
    "refines",
    "merged_into",
];

/// A proposed entry. `due` and `assignee` need a type with due dates (checked
/// against the catalog when the request runs), and
/// `extra` holds only fields of the caller's own, never the service's.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "WriteInboxFields", into = "WriteInboxFields")]
pub struct WriteInboxRequest {
    fields: WriteInboxFields,
}

/// The wire form of [`WriteInboxRequest`], before its rules are checked.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteInboxFields {
    pub entry_type: EntryTypeName,
    pub title: Line,
    pub body: Text,
    #[serde(default)]
    pub attribution: Option<ClaimAttribution>,
    #[serde(default)]
    pub sources: Vec<Line>,
    #[serde(default)]
    pub target_path: Option<EntryPath>,
    #[serde(default)]
    pub stale_after: Option<NaiveDate>,
    /// Commitments only.
    #[serde(default)]
    pub due: Option<NaiveDate>,
    /// Commitments only: the one person reminded (principal id or name).
    #[serde(default)]
    pub assignee: Option<Line>,
    #[serde(default)]
    pub extra: BTreeMap<String, Value>,
}

impl TryFrom<WriteInboxFields> for WriteInboxRequest {
    type Error = String;

    fn try_from(fields: WriteInboxFields) -> Result<Self, Self::Error> {
        for key in fields.extra.keys() {
            if SERVICE_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "`extra` cannot set `{key}`; it is a field of its own or set by the service"
                ));
            }
            let well_formed = !key.is_empty()
                && key.len() <= 64
                && key.chars().all(|character| {
                    character.is_ascii_lowercase()
                        || character.is_ascii_digit()
                        || matches!(character, '_' | '-')
                });
            if !well_formed {
                return Err(format!(
                    "`extra` field name `{key}`: use lowercase letters, digits, `_` or `-`"
                ));
            }
        }
        Ok(Self { fields })
    }
}

impl From<WriteInboxRequest> for WriteInboxFields {
    fn from(request: WriteInboxRequest) -> Self {
        request.fields
    }
}

impl WriteInboxRequest {
    pub fn fields(&self) -> &WriteInboxFields {
        &self.fields
    }

    pub fn into_fields(self) -> WriteInboxFields {
        self.fields
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOutcome {
    /// Written to the inbox for review.
    Proposed,
    /// Not written: the space already holds this knowledge.
    Duplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteInboxResponse {
    pub space_id: SpaceId,
    pub outcome: ProposalOutcome,
    pub inbox_path: Option<String>,
    pub target_path: Option<String>,
    pub attribution: ClaimAttribution,
    pub sources: Vec<String>,
    /// For a duplicate: the existing entry that already says this.
    pub duplicate_of: Option<String>,
    pub duplicate_reason: Option<DuplicateReason>,
    /// Existing entries the proposal contradicts.
    pub conflicts_with: Vec<String>,
    /// Existing entry the proposal adds to; a candidate for `merge`.
    pub refines: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxItemView {
    pub path: String,
    pub target_path: Option<String>,
    pub entry_type: String,
    pub title: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub author: Option<String>,
    pub sources: Vec<String>,
    pub stale_after: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    /// Commitments: the one person reminded.
    pub assignee: Option<String>,
    /// Verbatim source passages supporting an extracted proposal.
    pub quotes: Vec<String>,
    pub speaker: Option<String>,
    pub confidence: Option<f64>,
    pub extracted_by: Option<String>,
    pub conflicts_with: Vec<String>,
    pub refines: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListInboxResponse {
    pub space_id: SpaceId,
    pub items: Vec<InboxItemView>,
    pub page: PageInfo,
}

/// One review decision. Each carries only the fields that mean something
/// for it: a reject has nothing to edit, a merge needs its target.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReviewInboxRequest {
    /// Promote to the target path, applying any edits.
    Accept {
        inbox_path: EntryPath,
        #[serde(default)]
        destination_path: Option<EntryPath>,
        #[serde(default)]
        title: Option<Line>,
        #[serde(default)]
        body: Option<Text>,
        #[serde(default)]
        entry_type: Option<EntryTypeName>,
        #[serde(default)]
        stale_after: Option<NaiveDate>,
    },
    /// Change the proposal and keep it in the inbox; at least one field.
    Edit {
        inbox_path: EntryPath,
        #[serde(default)]
        destination_path: Option<EntryPath>,
        #[serde(default)]
        title: Option<Line>,
        #[serde(default)]
        body: Option<Text>,
        #[serde(default)]
        entry_type: Option<EntryTypeName>,
        #[serde(default)]
        stale_after: Option<NaiveDate>,
    },
    /// Fold the proposal into the existing entry at `merge_into`; `body`
    /// replaces both texts instead of appending.
    Merge {
        inbox_path: EntryPath,
        merge_into: EntryPath,
        #[serde(default)]
        body: Option<Text>,
    },
    /// Archive without promoting.
    Reject { inbox_path: EntryPath },
}

/// Field changes an `accept` or `edit` applies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryEdits {
    pub destination_path: Option<EntryPath>,
    pub title: Option<Line>,
    pub body: Option<Text>,
    pub entry_type: Option<EntryTypeName>,
    pub stale_after: Option<NaiveDate>,
}

impl EntryEdits {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What a review does, once the inbox path is taken out.
#[derive(Debug, Clone)]
pub enum ReviewAction {
    Accept(EntryEdits),
    Edit(EntryEdits),
    Merge {
        merge_into: EntryPath,
        body: Option<Text>,
    },
    Reject,
}

impl ReviewInboxRequest {
    pub fn inbox_path(&self) -> &EntryPath {
        match self {
            Self::Accept { inbox_path, .. }
            | Self::Edit { inbox_path, .. }
            | Self::Merge { inbox_path, .. }
            | Self::Reject { inbox_path } => inbox_path,
        }
    }

    pub fn into_action(self) -> (EntryPath, ReviewAction) {
        match self {
            Self::Accept {
                inbox_path,
                destination_path,
                title,
                body,
                entry_type,
                stale_after,
            } => (
                inbox_path,
                ReviewAction::Accept(EntryEdits {
                    destination_path,
                    title,
                    body,
                    entry_type,
                    stale_after,
                }),
            ),
            Self::Edit {
                inbox_path,
                destination_path,
                title,
                body,
                entry_type,
                stale_after,
            } => (
                inbox_path,
                ReviewAction::Edit(EntryEdits {
                    destination_path,
                    title,
                    body,
                    entry_type,
                    stale_after,
                }),
            ),
            Self::Merge {
                inbox_path,
                merge_into,
                body,
            } => (inbox_path, ReviewAction::Merge { merge_into, body }),
            Self::Reject { inbox_path } => (inbox_path, ReviewAction::Reject),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewInboxResponse {
    pub space_id: SpaceId,
    pub previous_path: String,
    pub final_path: String,
    pub status: String,
    pub reviewed_by: String,
    /// Other entries the review changed (contested entries, the archived proposal).
    pub updated_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestRequest {
    /// Where the material came from, such as `telegram` or `chat-export`.
    pub source_kind: Line,
    /// Locator inside that source, such as `chat-42/messages-100-180`.
    pub source_reference: Line,
    #[serde(default)]
    pub format: SourceFormat,
    /// The raw text (or JSON transcript for `chat-json`).
    pub content: Text,
    #[serde(default)]
    pub captured_at: Option<DateTime<Utc>>,
    /// Overrides the space's configured `owner_names` for this source.
    #[serde(default)]
    pub owner_names: Vec<Line>,
    /// Extract again even if entries already cite this exact payload.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestResponse {
    pub space_id: SpaceId,
    #[serde(flatten)]
    pub report: IngestReport,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CommitmentsQueryParams {
    /// Optional single space or comma-separated list of space IDs.
    #[serde(default)]
    pub spaces: Option<String>,
    /// Alias for filtering a single space (`?space=private`).
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
    /// Also list commitments marked done.
    #[serde(default)]
    pub include_completed: bool,
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

impl CommitmentsQueryParams {
    pub fn options(&self) -> ListCommitmentsOptions {
        ListCommitmentsOptions {
            include_inbox: self.include_inbox,
            include_archived: self.include_archived,
            include_completed: self.include_completed,
            page: Page::new(self.offset, self.limit, DEFAULT_PAGE_SIZE),
        }
    }
}

/// Which commitments `list_commitments` returns besides open live ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListCommitmentsOptions {
    pub include_inbox: bool,
    pub include_archived: bool,
    pub include_completed: bool,
    pub page: Page,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentView {
    pub space_id: SpaceId,
    pub path: String,
    pub title: Option<String>,
    pub status: String,
    pub due: Option<NaiveDate>,
    /// The date it was marked done.
    pub completed: Option<NaiveDate>,
    pub assignee: Option<String>,
    pub stale_after: Option<NaiveDate>,
    pub attribution: Option<ClaimAttribution>,
    pub sources: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListCommitmentsResponse {
    pub spaces: Vec<SpaceId>,
    pub commitments: Vec<CommitmentView>,
    pub page: PageInfo,
}

/// Mark a commitment done (on a date, default today) or reopen it; never both.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    try_from = "CompleteCommitmentFields",
    into = "CompleteCommitmentFields"
)]
pub struct CompleteCommitmentRequest {
    pub path: EntryPath,
    pub change: CommitmentChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitmentChange {
    Complete { on: Option<NaiveDate> },
    Reopen,
}

/// The wire form of [`CompleteCommitmentRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteCommitmentFields {
    pub path: EntryPath,
    /// Defaults to today (UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_on: Option<NaiveDate>,
    /// Clear the completion instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reopen: bool,
}

impl TryFrom<CompleteCommitmentFields> for CompleteCommitmentRequest {
    type Error = &'static str;

    fn try_from(fields: CompleteCommitmentFields) -> Result<Self, Self::Error> {
        let change = match (fields.reopen, fields.completed_on) {
            (true, Some(_)) => return Err("give `completed_on` or `reopen`, not both"),
            (true, None) => CommitmentChange::Reopen,
            (false, on) => CommitmentChange::Complete { on },
        };
        Ok(Self {
            path: fields.path,
            change,
        })
    }
}

impl From<CompleteCommitmentRequest> for CompleteCommitmentFields {
    fn from(request: CompleteCommitmentRequest) -> Self {
        let (completed_on, reopen) = match request.change {
            CommitmentChange::Complete { on } => (on, false),
            CommitmentChange::Reopen => (None, true),
        };
        Self {
            path: request.path,
            completed_on,
            reopen,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteCommitmentResponse {
    pub space_id: SpaceId,
    pub path: String,
    pub completed: Option<NaiveDate>,
    pub updated_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceOrigin {
    /// Nothing stored: no reminders until the user or config sets a preference.
    Default,
    Config,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPreferenceView {
    pub preference: NotificationPreference,
    pub source: PreferenceOrigin,
    pub updated_at: Option<DateTime<Utc>>,
    /// Channel names this server can deliver through.
    pub available_channels: Vec<String>,
}

/// Changes to the caller's reminder settings; omitted fields keep their
/// current value. Saving any change turns reminders on unless `enabled` is
/// `false`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPreferenceUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub channels: Option<BTreeSet<ChannelName>>,
    #[serde(default)]
    pub lead_days: Option<LeadDays>,
    #[serde(default)]
    pub remind_on_due_date: Option<bool>,
    #[serde(default)]
    pub overdue_repeat_days: Option<u32>,
    #[serde(default)]
    pub overdue_horizon_days: Option<u32>,
    #[serde(default)]
    pub deliver_at: Option<DeliveryTime>,
    #[serde(default)]
    pub timezone: Option<chrono_tz::Tz>,
    #[serde(default)]
    pub spaces: Option<BTreeSet<SpaceId>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemindersQueryParams {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

/// Just a page of a list, for lists with no other filters.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageQuery {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRemindersResponse {
    pub reminders: Vec<ReminderRecord>,
    pub page: PageInfo,
}

/// Who a token belongs to and what it may do, for clients that adapt their UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub principal: Principal,
    pub token_id: String,
    pub token_operations: BTreeSet<Operation>,
    /// Personal operations (outside any space) this token allows.
    pub personal_operations: BTreeSet<Operation>,
    /// Configured spaces the token covers and the principal is a member of.
    pub spaces: Vec<SessionSpaceView>,
    /// Whether reminders are configured on this server.
    pub reminders_available: bool,
    /// Whether this token may use the admin API.
    #[serde(default)]
    pub admin: bool,
    /// The entry types this server offers, for pickers.
    pub entry_types: Vec<EntryType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpaceView {
    pub space_id: SpaceId,
    pub role: SpaceRole,
    /// Allowed by both the token scope and the role.
    pub operations: BTreeSet<Operation>,
    /// Who else belongs to the space, for choosing an assignee.
    pub members: Vec<SpaceMemberView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceMemberView {
    pub principal_id: String,
    pub display_name: String,
    pub role: SpaceRole,
}

const LINK_CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Digits in a link code (5 bits each, 60 bits in all).
pub const LINK_CODE_DIGITS: usize = 12;

/// A one-time code linking a chat account to a user: twelve digits of
/// Crockford base32, shown as `XXXX-XXXX-XXXX`. Parsing ignores case, dashes
/// and spaces, and reads the look-alike letters O, I and L as 0, 1 and 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LinkCode(String);

impl LinkCode {
    /// A fresh random code.
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; LINK_CODE_DIGITS];
        getrandom::fill(&mut bytes)?;
        let digits = bytes
            .iter()
            .map(|byte| LINK_CODE_ALPHABET[usize::from(byte & 0x1f)] as char)
            .collect();
        Ok(Self(digits))
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut digits = String::with_capacity(LINK_CODE_DIGITS);
        for character in raw.chars().filter(|c| !matches!(c, '-' | ' ')) {
            let upper = match character.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            if !upper.is_ascii() || !LINK_CODE_ALPHABET.contains(&(upper as u8)) {
                return Err(format!("link code: `{character}` is not a valid digit"));
            }
            digits.push(upper);
        }
        if digits.len() != LINK_CODE_DIGITS {
            return Err(format!(
                "link code: expected {LINK_CODE_DIGITS} digits, got {}",
                digits.len()
            ));
        }
        Ok(Self(digits))
    }

    /// The normalized digits, for hashing.
    pub fn digits(&self) -> &str {
        &self.0
    }

    /// `XXXX-XXXX-XXXX`.
    pub fn display(&self) -> String {
        self.0
            .as_bytes()
            .chunks(4)
            .map(|group| std::str::from_utf8(group).expect("ASCII digits"))
            .collect::<Vec<_>>()
            .join("-")
    }
}

impl TryFrom<String> for LinkCode {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<LinkCode> for String {
    fn from(code: LinkCode) -> Self {
        code.display()
    }
}

/// A fresh link code, shown once to the user who asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkCodeView {
    pub code: LinkCode,
    pub expires_at: DateTime<Utc>,
}

/// A chat bot hands in the code its user typed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedeemLinkCodeRequest {
    pub code: LinkCode,
    /// Names the chat in the token's description, such as `telegram 12345`.
    #[serde(default)]
    pub label: Option<Line>,
}

/// The token a redeemed code yields; its secret is shown only here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedAccountView {
    pub principal: Principal,
    pub token_id: String,
    pub token: String,
    pub operations: BTreeSet<Operation>,
}

/// A chat link's token was revoked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkView {
    pub token_id: String,
}

#[cfg(test)]
mod link_code_tests {
    use super::LinkCode;

    #[test]
    fn codes_parse_leniently_and_display_in_groups() {
        let code = LinkCode::parse("abcd-efgh 2345").unwrap();
        assert_eq!(code.digits(), "ABCDEFGH2345");
        assert_eq!(code.display(), "ABCD-EFGH-2345");
        assert_eq!(
            LinkCode::parse("OIL0-0000-0000").unwrap().digits(),
            "011000000000"
        );
        assert!(LinkCode::parse("ABCD-EFGH-234").is_err());
        assert!(LinkCode::parse("ABCD-EFGH-23456").is_err());
        assert!(LinkCode::parse("ABCD-EFGH-234U").is_err());
        assert!(LinkCode::parse("ABCD-EFGH-234é").is_err());
    }

    #[test]
    fn generated_codes_are_well_formed_and_differ() {
        let first = LinkCode::generate().unwrap();
        assert_eq!(LinkCode::parse(&first.display()).unwrap(), first);
        assert_ne!(first, LinkCode::generate().unwrap());
    }
}
