use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::{ChannelName, ClaimAttribution, EntryType, EntryTypeName, Line, Text};
use mnemosyne_ingest::{DuplicateReason, IngestReport, SourceFormat};
use mnemosyne_notify::{
    CronSchedule, DeliveryTime, LeadDays, NotificationPreference, ReminderRecord,
};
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
    pub hits: Vec<SearchHitView>,
    pub page: PageInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryView {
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
    /// Entries this one links to, as written (`path`, without `.md`).
    pub outgoing_links: Vec<String>,
    /// Entries linking here, as `path.md`.
    pub backlinks: Vec<String>,
    /// Each link target as written in `body`, with the entry it leads to
    /// (`path.md`).
    #[serde(default)]
    pub links: BTreeMap<String, String>,
}

/// Frontmatter keys the service sets itself; `extra` may not touch them.
pub const SERVICE_KEYS: [&str; 21] = [
    "type",
    "title",
    "status",
    "stale_after",
    "sources",
    "author",
    "attribution",
    "due",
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
    "remind",
    "remind_until",
];

/// A proposed entry. `due` needs a type with due dates (checked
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
    /// Types with schedules only: a cron line (`0 9 * * SAT`), read in the
    /// owner's time zone.
    #[serde(default)]
    pub remind: Option<CronSchedule>,
    /// With `remind`: no reminders after this date.
    #[serde(default)]
    pub remind_until: Option<NaiveDate>,
    #[serde(default)]
    pub extra: BTreeMap<String, Value>,
}

impl TryFrom<WriteInboxFields> for WriteInboxRequest {
    type Error = String;

    fn try_from(fields: WriteInboxFields) -> Result<Self, Self::Error> {
        if fields.remind_until.is_some() && fields.remind.is_none() {
            return Err("`remind_until` needs a `remind` schedule".to_owned());
        }
        for key in fields.extra.keys() {
            check_extra_key(key)?;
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
    /// Not written: the vault already holds this knowledge.
    Duplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteInboxResponse {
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
    /// The conflict judge looks at the proposal shortly, in the background;
    /// the inbox shows what it finds.
    #[serde(default)]
    pub conflict_check_pending: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxItemView {
    pub path: String,
    /// Where Accept puts it unless an edit names another path.
    #[serde(default)]
    pub destination: Option<String>,
    /// An entry already exists there: Accept would be refused, so merge into
    /// it or choose another path.
    #[serde(default)]
    pub destination_exists: bool,
    pub target_path: Option<String>,
    pub entry_type: String,
    pub title: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub author: Option<String>,
    pub sources: Vec<String>,
    pub stale_after: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    /// Verbatim source passages supporting an extracted proposal.
    pub quotes: Vec<String>,
    pub speaker: Option<String>,
    pub confidence: Option<f64>,
    pub extracted_by: Option<String>,
    pub conflicts_with: Vec<String>,
    pub refines: Option<String>,
    /// The conflict judge has yet to look at it.
    #[serde(default)]
    pub conflict_check_pending: bool,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListInboxResponse {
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
    pub previous_path: String,
    pub final_path: String,
    pub status: String,
    pub reviewed_by: String,
    /// Other entries the review changed (contested entries, the archived proposal).
    pub updated_paths: Vec<String>,
}

/// Ask the chat model to combine a proposal with an existing entry.
/// Nothing changes: the draft is a suggested `body` for a `merge` review.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeDraftRequest {
    pub inbox_path: EntryPath,
    pub merge_into: EntryPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeDraftResponse {
    pub inbox_path: String,
    pub merge_into: String,
    /// The suggested merged body, to check and edit before merging.
    pub body: String,
    /// `provider/model` that wrote the draft.
    pub drafted_by: String,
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
    /// Overrides the configured `owner_names` for this source.
    #[serde(default)]
    pub owner_names: Vec<Line>,
    /// Extract again even if entries already cite this exact payload.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitmentsQueryParams {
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
    pub path: String,
    pub title: Option<String>,
    pub status: String,
    pub due: Option<NaiveDate>,
    /// The date it was marked done.
    pub completed: Option<NaiveDate>,
    pub stale_after: Option<NaiveDate>,
    pub attribution: Option<ClaimAttribution>,
    pub sources: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListCommitmentsResponse {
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
    pub path: String,
    pub completed: Option<NaiveDate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceOrigin {
    /// Nothing stored: no reminders until the owner or config sets a preference.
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

/// Changes to the owner's reminder settings; omitted fields keep their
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

/// What this server offers, for clients that adapt their UI. Any client with
/// the owner token may do everything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    /// Whether reminders are configured on this server.
    pub reminders_available: bool,
    /// The entry types this server offers, for pickers.
    pub entry_types: Vec<EntryType>,
}

const LINK_CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Digits in a link code (5 bits each, 60 bits in all).
pub const LINK_CODE_DIGITS: usize = 12;

/// A one-time code linking a chat account to the owner: twelve digits of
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

/// A fresh link code, shown once to whoever asked for it.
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
    /// Names the chat, such as `telegram 12345`, for the server log.
    #[serde(default)]
    pub label: Option<Line>,
}

/// What a redeemed code yields: the owner token, for the linked chat's bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedAccountView {
    pub token: String,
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

// ---------------------------------------------------------------------------
// Set reminders

/// How long to wait: `10m`, `2h30m`, `3d`, `1w`; from one minute to a year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WaitFor(chrono::Duration);

impl WaitFor {
    pub fn duration(self) -> chrono::Duration {
        self.0
    }
}

impl TryFrom<String> for WaitFor {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let invalid = || format!("`{text}`: write a wait such as `10m`, `2h30m`, `3d` or `1w`");
        let mut total = chrono::Duration::zero();
        let mut digits = String::new();
        for character in text.trim().chars() {
            if character.is_ascii_digit() {
                digits.push(character);
                continue;
            }
            let amount: i64 = digits.parse().map_err(|_| invalid())?;
            digits.clear();
            total += match character {
                'm' => chrono::Duration::minutes(amount),
                'h' => chrono::Duration::hours(amount),
                'd' => chrono::Duration::days(amount),
                'w' => chrono::Duration::weeks(amount),
                _ => return Err(invalid()),
            };
        }
        if !digits.is_empty() || total < chrono::Duration::minutes(1) {
            return Err(invalid());
        }
        if total > chrono::Duration::days(366) {
            return Err(format!("`{text}`: a reminder is at most a year away"));
        }
        Ok(Self(total))
    }
}

impl From<WaitFor> for String {
    fn from(wait: WaitFor) -> Self {
        let minutes = wait.0.num_minutes();
        format!("{minutes}m")
    }
}

/// When a set reminder fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReminderTime {
    /// After a wait.
    In(WaitFor),
    /// At a time: with an offset as given, without one in `timezone` (or the
    /// owner's time zone).
    At {
        at: chrono::NaiveDateTime,
        offset: Option<chrono::FixedOffset>,
        timezone: Option<chrono_tz::Tz>,
    },
    /// Again and again on a cron schedule, in `timezone` (or the owner's).
    Cron {
        cron: CronSchedule,
        timezone: Option<chrono_tz::Tz>,
    },
}

/// A reminder for the owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "SetReminderFields", into = "SetReminderFields")]
pub struct SetReminderRequest {
    pub message: Line,
    pub time: ReminderTime,
    /// An entry it is about, by path.
    pub link: Option<String>,
    /// Channels to use; empty means your reminder channels.
    pub channels: BTreeSet<ChannelName>,
}

/// The wire form of [`SetReminderRequest`]: exactly one of `in`, `at`, `cron`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetReminderFields {
    pub message: Line,
    #[serde(default, rename = "in", skip_serializing_if = "Option::is_none")]
    pub in_: Option<WaitFor>,
    /// `2026-12-16T18:30` (in `timezone`, or yours) or with an offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<CronSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<chrono_tz::Tz>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Line>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub channels: BTreeSet<ChannelName>,
}

impl TryFrom<SetReminderFields> for SetReminderRequest {
    type Error = String;

    fn try_from(fields: SetReminderFields) -> Result<Self, Self::Error> {
        let time = match (fields.in_, fields.at, fields.cron, fields.timezone) {
            (Some(wait), None, None, None) => ReminderTime::In(wait),
            (Some(_), None, None, Some(_)) => {
                return Err("`timezone` goes with `at` or `cron`, not `in`".to_owned());
            }
            (None, Some(at), None, timezone) => {
                let at = at.trim();
                if let Ok(exact) = chrono::DateTime::parse_from_rfc3339(at) {
                    if timezone.is_some() {
                        return Err("`at` has an offset already; leave out `timezone`".to_owned());
                    }
                    ReminderTime::At {
                        at: exact.naive_local(),
                        offset: Some(*exact.offset()),
                        timezone: None,
                    }
                } else {
                    let local = chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%dT%H:%M")
                        .or_else(|_| chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M"))
                        .map_err(|_| {
                            format!(
                                "`at` `{at}`: write `2026-12-16T18:30`, optionally with an offset"
                            )
                        })?;
                    ReminderTime::At {
                        at: local,
                        offset: None,
                        timezone,
                    }
                }
            }
            (None, None, Some(cron), timezone) => ReminderTime::Cron { cron, timezone },
            (None, None, None, _) => {
                return Err(
                    "say when: `in` (`10m`), `at` (a time) or `cron` (a schedule)".to_owned(),
                );
            }
            _ => return Err("give only one of `in`, `at` and `cron`".to_owned()),
        };
        Ok(Self {
            message: fields.message,
            time,
            link: fields.link.map(String::from),
            channels: fields.channels,
        })
    }
}

impl From<SetReminderRequest> for SetReminderFields {
    fn from(request: SetReminderRequest) -> Self {
        let mut fields = Self {
            message: request.message,
            in_: None,
            at: None,
            cron: None,
            timezone: None,
            link: request.link.and_then(|link| Line::new(&link).ok()),
            channels: request.channels,
        };
        match request.time {
            ReminderTime::In(wait) => fields.in_ = Some(wait),
            ReminderTime::At {
                at,
                offset,
                timezone,
            } => {
                fields.at = Some(match offset {
                    Some(offset) => at
                        .and_local_timezone(offset)
                        .single()
                        .map_or_else(|| at.to_string(), |exact| exact.to_rfc3339()),
                    None => at.format("%Y-%m-%dT%H:%M").to_string(),
                });
                fields.timezone = timezone;
            }
            ReminderTime::Cron { cron, timezone } => {
                fields.cron = Some(cron);
                fields.timezone = timezone;
            }
        }
        fields
    }
}

/// Snooze a sent reminder: it comes back after the wait (default 10 minutes).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnoozeRequest {
    #[serde(default, rename = "in")]
    pub in_: Option<WaitFor>,
}

/// A set reminder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetReminderView {
    pub reminder_id: String,
    pub message: String,
    /// The entry it is about, by path.
    pub link: Option<String>,
    /// `once`, or the cron line.
    pub repeat: String,
    pub timezone: Option<String>,
    pub next_fire_at: Option<DateTime<Utc>>,
    pub state: String,
    pub channels: Vec<String>,
}

/// One reminder to come: a set reminder, or an entry's schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpcomingReminder {
    /// `set` or `schedule`.
    pub source: String,
    /// Set reminders only: cancel it with this.
    pub reminder_id: Option<String>,
    pub title: String,
    pub link: Option<String>,
    /// `once`, or the cron line.
    pub repeat: String,
    pub next_fire_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpcomingRemindersResponse {
    pub reminders: Vec<UpcomingReminder>,
    pub page: PageInfo,
}

// ---------------------------------------------------------------------------
// Ingest jobs

/// A source queued for extraction, and how far it got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestJobView {
    pub job_id: String,
    /// `queued`, `running`, `done`, `failed` or `cancelled`.
    pub state: String,
    pub source_kind: String,
    pub source_reference: String,
    pub parts_done: usize,
    pub parts_total: usize,
    /// A running job was asked to stop; it does after its current part.
    pub cancel_requested: bool,
    /// What extraction proposed, once done.
    pub report: Option<IngestReport>,
    /// Why it failed.
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Which ingest jobs to list.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestJobsQuery {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestJobsResponse {
    pub jobs: Vec<IngestJobView>,
    pub page: PageInfo,
}

/// A change to a field that may be absent: a new value, or `null` to remove it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Patch<T> {
    Set(T),
    Clear,
}

impl<T> Patch<T> {
    pub fn into_option(self) -> Option<T> {
        match self {
            Self::Set(value) => Some(value),
            Self::Clear => None,
        }
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => value.serialize(serializer),
            Self::Clear => serializer.serialize_none(),
        }
    }
}

/// Reads a field that is left out (no change), `null` (remove it) or a value.
fn patch<'de, D, T>(deserializer: D) -> Result<Option<Patch<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(match Option::<T>::deserialize(deserializer)? {
        Some(value) => Patch::Set(value),
        None => Patch::Clear,
    }))
}

/// The statuses an entry may be given directly; `inbox` is the review's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Active,
    Contested,
    Stale,
    /// Moves the entry under `archive/` unless `path` says where.
    Archived,
}

impl From<EntryStatus> for mnemosyne_core::LifecycleStatus {
    fn from(status: EntryStatus) -> Self {
        match status {
            EntryStatus::Active => Self::Active,
            EntryStatus::Contested => Self::Contested,
            EntryStatus::Stale => Self::Stale,
            EntryStatus::Archived => Self::Archived,
        }
    }
}

/// Changes to an existing entry: any of its fields, and its path. Fields
/// left out stay as they are; `null` removes an optional one. Whether `due`
/// and `remind` suit the entry's type, and whether the new path is free, is
/// checked when the request runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "UpdateEntryFields", into = "UpdateEntryFields")]
pub struct UpdateEntryRequest {
    fields: UpdateEntryFields,
}

/// The wire form of [`UpdateEntryRequest`], before its rules are checked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateEntryFields {
    /// A new path: the entry is renamed or moved, and every link to it with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<EntryPath>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Patch<Line>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_type: Option<EntryTypeName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<EntryStatus>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub stale_after: Option<Patch<NaiveDate>>,
    /// Types with due dates only.
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub due: Option<Patch<NaiveDate>>,
    /// Types with schedules only.
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub remind: Option<Patch<CronSchedule>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub remind_until: Option<Patch<NaiveDate>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub attribution: Option<Patch<ClaimAttribution>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub author: Option<Patch<Line>>,
    /// Replaces the sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Line>>,
    /// Fields of your own: a value sets one, `null` removes it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Option<Value>>,
}

impl TryFrom<UpdateEntryFields> for UpdateEntryRequest {
    type Error = String;

    fn try_from(fields: UpdateEntryFields) -> Result<Self, Self::Error> {
        let unchanged = fields.path.is_none()
            && fields.title.is_none()
            && fields.entry_type.is_none()
            && fields.body.is_none()
            && fields.status.is_none()
            && fields.stale_after.is_none()
            && fields.due.is_none()
            && fields.remind.is_none()
            && fields.remind_until.is_none()
            && fields.attribution.is_none()
            && fields.author.is_none()
            && fields.sources.is_none()
            && fields.extra.is_empty();
        if unchanged {
            return Err("an update needs at least one changed field".to_owned());
        }
        if matches!(fields.remind, Some(Patch::Clear))
            && matches!(fields.remind_until, Some(Patch::Set(_)))
        {
            return Err("`remind_until` needs a `remind` schedule".to_owned());
        }
        for key in fields.extra.keys() {
            check_extra_key(key)?;
        }
        Ok(Self { fields })
    }
}

impl From<UpdateEntryRequest> for UpdateEntryFields {
    fn from(request: UpdateEntryRequest) -> Self {
        request.fields
    }
}

impl UpdateEntryRequest {
    pub fn into_fields(self) -> UpdateEntryFields {
        self.fields
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateEntryResponse {
    pub previous_path: String,
    pub path: String,
    pub status: String,
    /// Other entries whose links (or references) were rewritten to the new path.
    pub relinked: Vec<String>,
    /// Recorded and set reminders that moved with the entry.
    pub reminders_moved: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteEntryResponse {
    pub path: String,
    /// Entries whose links led here and now lead nowhere.
    pub dangling_links_from: Vec<String>,
}

/// Who said a turn of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConverseRole {
    User,
    Assistant,
}

/// One turn of a conversation with the assistant, as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConverseTurn {
    pub role: ConverseRole,
    pub text: Text,
}

/// The most turns a conversation sends at once; clients drop older ones.
pub const MAX_CONVERSE_TURNS: usize = 60;

/// A conversation so far, ending with what the owner just said. The
/// assistant keeps no memory of earlier calls: clients send the turns
/// they want it to remember.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "ConverseFields")]
pub struct ConverseRequest {
    messages: Vec<ConverseTurn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConverseFields {
    messages: Vec<ConverseTurn>,
}

impl TryFrom<ConverseFields> for ConverseRequest {
    type Error = String;

    fn try_from(fields: ConverseFields) -> Result<Self, Self::Error> {
        match fields.messages.last() {
            None => return Err("`messages` is empty".to_owned()),
            Some(last) if last.role != ConverseRole::User => {
                return Err("the last message must be the owner's (`role: user`)".to_owned());
            }
            Some(_) => {}
        }
        if fields.messages.len() > MAX_CONVERSE_TURNS {
            return Err(format!(
                "at most {MAX_CONVERSE_TURNS} messages; drop the oldest"
            ));
        }
        Ok(Self {
            messages: fields.messages,
        })
    }
}

impl ConverseRequest {
    pub fn messages(&self) -> &[ConverseTurn] {
        &self.messages
    }
}

/// What the assistant did with one tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActionView {
    pub tool: String,
    pub ok: bool,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConverseResponse {
    /// The assistant's answer.
    pub reply: String,
    /// The tools it used, in order.
    pub actions: Vec<AgentActionView>,
}

/// A field of the caller's own: a well-formed name the service does not use.
fn check_extra_key(key: &str) -> Result<(), String> {
    if SERVICE_KEYS.contains(&key) {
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
    if well_formed {
        Ok(())
    } else {
        Err(format!(
            "`extra` field name `{key}`: use lowercase letters, digits, `_` or `-`"
        ))
    }
}
