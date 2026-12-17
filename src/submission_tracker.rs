//! Submission Tracker — Lifecycle State Machine
//!
//! Manages the full lifecycle of a report submission from dispatch to final
//! resolution (accepted or rejected).
//!
//! State machine transitions:
//!
//! ```text
//! Draft ──▶ Validated ──▶ Submitted ──▶ Acknowledged ──▶ Accepted  (terminal)
//!                                              │
//!                                              └──▶ Rejected ──▶ Resubmitted (attempt+1)
//!                                                                       │
//!                                                                (back to Submitted)
//! ```
//!
//! Any state can transition to `Cancelled` (operator action) or `Overdue`
//! (deadline check).
//!
//! # Retry policy
//!
//! On rejection or transient failures the tracker creates a new
//! `RegulatorySubmission` with `attempt` incremented.  If `attempt` exceeds
//! `AuthorityConfig::max_retries`, the report is set to `Rejected` (terminal).
//!
//! Retry delay respects `retry_delay_seconds` and optionally doubles it on each
//! attempt when `exponential_backoff` is `true`.

use soroban_sdk::{contracttype, Address, Bytes, BytesN, Env, Symbol, Vec};

use crate::rbac::RbacManager;
use crate::regulatory_reporting::{
    AuthorityConfig, RegulatoryAuthority, RegulatoryReport, RegulatorySubmission,
    ReportAction, ReportStatus, ReportingError, SubmissionAcknowledgment,
};

// ─────────────────────────────────────────────────────────────────────────────
// Deterministic bounds and overflow-safety limits
// ─────────────────────────────────────────────────────────────────────────────

/// Maximum number of automatic retry attempts permitted (u32 domain guard).
pub const MAX_RETRY_ATTEMPTS: u32 = 1_000;

/// Maximum acknowledgment payload length in bytes (malformed-input guard).
pub const MAX_ACK_PAYLOAD_LEN: u32 = 64 * 1024; // 64 KiB

/// Maximum number of machine-readable error codes per acknowledgment.
pub const MAX_ERROR_CODES: u32 = 64;

/// Maximum rejection-reason length in bytes.
pub const MAX_REJECTION_REASON_LEN: u32 = 4 * 1024; // 4 KiB

/// Maximum source event IDs tracked on a single report.
pub const MAX_SOURCE_EVENT_IDS: u32 = 1_024;

/// Cap on exponential back-off factor to prevent u64 overflow in retry_after.
pub const MAX_BACKOFF_FACTOR: u64 = 1u64 << 30; // ~34 years of seconds at base=1

// ─────────────────────────────────────────────────────────────────────────────
// Access control
// ─────────────────────────────────────────────────────────────────────────────

/// Require `caller` to be an authenticated, non-suspended submitter (or
/// higher), mapping RBAC failures onto the reporting pipeline's error domain.
///
/// Precondition: `caller` must already have authenticated (e.g. via
/// `require_auth`) in the calling entry point; this helper only checks the
/// stored RBAC role/suspension state. Every RBAC failure — missing role,
/// insufficient rank, or suspension — maps to
/// `ReportingError::UnauthorizedEntity` so callers cannot distinguish them.
fn require_active_submitter(env: &Env, caller: &Address) -> Result<(), ReportingError> {
    RbacManager::require_active_submitter(env, caller)
        .map_err(|_| ReportingError::UnauthorizedEntity)
}

// ─────────────────────────────────────────────────────────────────────────────
// Transition guard
// ─────────────────────────────────────────────────────────────────────────────

/// Returns `Ok(())` if transitioning from `current` to `next` is valid,
/// or `Err(ReportingError::InvalidStatusTransition)` otherwise.
///
/// Allowed: Draft→Validated/Cancelled, Validated→Submitted/Cancelled,
/// Submitted→Acknowledged/Rejected/Cancelled/Overdue,
/// Acknowledged→Accepted/Rejected/Cancelled, Rejected→Submitted
/// (resubmission)/Cancelled. Accepted, Cancelled, and Overdue are
/// terminal: every transition out of them is rejected, including
/// self-transitions. Pure check — it neither persists the new status nor
/// authorizes the caller; entry points must do both.
pub fn check_transition(
    current: ReportStatus,
    next: ReportStatus,
) -> Result<(), ReportingError> {
    let allowed = match current {
        ReportStatus::Draft       => matches!(next, ReportStatus::Validated | ReportStatus::Cancelled),
        ReportStatus::Validated   => matches!(next, ReportStatus::Submitted  | ReportStatus::Cancelled),
        ReportStatus::Submitted   => matches!(next, ReportStatus::Acknowledged | ReportStatus::Rejected | ReportStatus::Cancelled | ReportStatus::Overdue),
        ReportStatus::Acknowledged => matches!(next, ReportStatus::Accepted  | ReportStatus::Rejected  | ReportStatus::Cancelled),
        ReportStatus::Rejected    => matches!(next, ReportStatus::Submitted  | ReportStatus::Cancelled),  // resubmission
        // Terminal states
        ReportStatus::Accepted | ReportStatus::Cancelled | ReportStatus::Overdue => false,
    };

    if allowed {
        Ok(())
    } else {
        Err(ReportingError::InvalidStatusTransition)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Submission creation
// ─────────────────────────────────────────────────────────────────────────────

/// Compute a deterministic submission ID from report_id + attempt number.
///
/// The ID is `sha256(report_id || attempt.to_le_bytes())`, so the same
/// `(report_id, attempt)` pair always yields the same ID and distinct
/// attempts never collide short of a hash collision. Integrators may
/// recompute it off-chain to look up a submission. No storage access,
/// authorization check, or failure mode.
pub fn compute_submission_id(env: &Env, report_id: &BytesN<32>, attempt: u32) -> BytesN<32> {
    let mut buf = report_id.to_bytes();
    buf.extend_from_array(&attempt.to_le_bytes());
    env.crypto().sha256(&buf).to_bytes()
}

/// Build a new `RegulatorySubmission` for the given report and attempt number.
///
/// Authorization: `caller` must be an authenticated, non-suspended
/// submitter or higher, otherwise `ReportingError::UnauthorizedEntity`.
/// Preconditions enforced after the auth check: the report must not be
/// `Draft` (`InvalidStatusTransition`), `config` must be enabled
/// (`AuthorityDisabled`), `now` must not exceed the report deadline
/// (`DeadlineExceeded`), and `attempt` must be within both the global and
/// per-authority retry bounds (`MaxRetriesExceeded`). On success the
/// returned submission carries the deterministic ID from
/// [`compute_submission_id`]; persisting it is the caller's job.
pub fn create_submission(
    env: &Env,
    caller: &Address,
    report: &RegulatoryReport,
    attempt: u32,
    config: &AuthorityConfig,
    now: u64,
) -> Result<RegulatorySubmission, ReportingError> {
    // RBAC: only an authenticated, non-suspended submitter (or higher) may create submissions.
    require_active_submitter(env, caller)?;
    create_submission_unchecked(env, caller, report, attempt, config, now)
}

/// `create_submission` without the RBAC/auth check (see
/// `ingest_acknowledgment_unchecked`).
fn create_submission_unchecked(
    env: &Env,
    caller: &Address,
    report: &RegulatoryReport,
    attempt: u32,
    config: &AuthorityConfig,
    now: u64,
) -> Result<RegulatorySubmission, ReportingError> {
    // Validate state
    if report.status == ReportStatus::Draft {
        return Err(ReportingError::InvalidStatusTransition);
    }
    if !config.enabled {
        return Err(ReportingError::AuthorityDisabled);
    }
    if now > report.deadline {
        return Err(ReportingError::DeadlineExceeded);
    }
    // Deterministic upper bound on attempts to keep the attempt domain bounded.
    if attempt > MAX_RETRY_ATTEMPTS {
        return Err(ReportingError::MaxRetriesExceeded);
    }
    if attempt > config.max_retries {
        return Err(ReportingError::MaxRetriesExceeded);
    }

    // Compute retry-after for back-off using saturating/checked arithmetic only.
    let retry_after = if attempt > 1 {
        let base = config.retry_delay_seconds as u64;
        if config.exponential_backoff {
            // 2^(attempt-1) * base, capped to avoid u64 overflow.
            let shift = attempt - 1;
            let factor: u64 = if shift >= 63 {
                MAX_BACKOFF_FACTOR
            } else {
                1u64.checked_shl(shift).unwrap_or(MAX_BACKOFF_FACTOR)
            };
            let delayed = base.saturating_mul(factor).min(MAX_BACKOFF_FACTOR);
            now.saturating_add(delayed.min(86_400))
        } else {
            now.saturating_add(base)
        }
    } else {
        0 // submit immediately on first attempt
    };

    let id = compute_submission_id(env, &report.id, attempt);

    let submission = RegulatorySubmission {
        id,
        report_id: report.id.clone(),
        attempt,
        submitted_at: now,
        endpoint: config.endpoint.clone(),
        reference_number: None,
        response_code: 0,
        response_payload: Bytes::new(env),
        status: ReportStatus::Submitted,
        retry_eligible: attempt < config.max_retries,
        retry_after,
    };

    // Audit trail event: submission dispatched (tamper-evident, persisted off-chain).
    emit_audit_event(
        env,
        caller,
        "submission_created",
        &submission.id,
        &Bytes::from_slice(env, b"ok"),
        now,
    );

    Ok(submission)
}

/// Emit a tamper-evident audit event for a state-mutating submission-tracker action.
fn emit_audit_event(
    env: &Env,
    actor: &Address,
    operation: &str,
    target_id: &BytesN<32>,
    outcome: &Bytes,
    timestamp: u64,
) {
    let topic = (Symbol::new(env, "submission_tracker"), Symbol::new(env, operation));
    env.events().publish(
        topic,
        (actor.clone(), timestamp, target_id.clone(), outcome.clone()),
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Acknowledgment ingestion
// ─────────────────────────────────────────────────────────────────────────────

/// Compute an acknowledgment ID from submission_id + received_at timestamp.
pub fn compute_ack_id(env: &Env, submission_id: &BytesN<32>, received_at: u64) -> BytesN<32> {
    let mut buf = submission_id.to_bytes();
    buf.extend_from_array(&received_at.to_le_bytes());
    env.crypto().sha256(&buf).to_bytes()
}

/// Compute the hash of an acknowledgment payload for tamper-evidence.
pub fn compute_ack_hash(env: &Env, payload: &Bytes) -> BytesN<32> {
    env.crypto().sha256(payload).to_bytes()
}

/// Ingest a raw acknowledgment response from the authority's API.
///
/// `payload`          — raw response body bytes
/// `reference_number` — authority-assigned reference ID from the response
/// `accepted`         — whether the authority accepted the report
/// `rejection_reason` — human-readable rejection description (empty on accept)
/// `error_codes`      — machine-readable error codes (empty on accept)
/// Test wrapper: run `super::ingest_acknowledgment` in the harness frame.
#[allow(clippy::too_many_arguments)]
pub fn ingest_acknowledgment(
    env: &Env,
    caller: &Address,
    submission: &RegulatorySubmission,
    payload: Bytes,
    reference_number: Bytes,
    accepted: bool,
    rejection_reason: Bytes,
    error_codes: Vec<Bytes>,
    received_at: u64,
) -> Result<SubmissionAcknowledgment, ReportingError> {
    // RBAC: only an authenticated, non-suspended submitter (or higher) may ingest acknowledgments.
    require_active_submitter(env, caller)?;
    ingest_acknowledgment_unchecked(
        env,
        caller,
        submission,
        payload,
        reference_number,
        accepted,
        rejection_reason,
        error_codes,
        received_at,
    )
}

/// `ingest_acknowledgment` without the RBAC/auth check, for callers that have
/// already authenticated `caller` in the current frame (Soroban rejects a
/// second `require_auth` for the same address within one invocation).
#[allow(clippy::too_many_arguments)]
fn ingest_acknowledgment_unchecked(
    env: &Env,
    caller: &Address,
    submission: &RegulatorySubmission,
    payload: Bytes,
    reference_number: Bytes,
    accepted: bool,
    rejection_reason: Bytes,
    error_codes: Vec<Bytes>,
    received_at: u64,
) -> Result<SubmissionAcknowledgment, ReportingError> {
    // The submission must be in Submitted state to receive an ack
    if submission.status != ReportStatus::Submitted
        && submission.status != ReportStatus::Acknowledged
    {
        return Err(ReportingError::InvalidStatusTransition);
    }
    if reference_number.is_empty() {
        return Err(ReportingError::AcknowledgmentOrphan);
    }

    // Malformed-input bounds: reject oversized payloads and error-code lists.
    if payload.len() > MAX_ACK_PAYLOAD_LEN {
        return Err(ReportingError::InvalidFieldValue);
    }
    if rejection_reason.len() > MAX_REJECTION_REASON_LEN {
        return Err(ReportingError::InvalidFieldValue);
    }
    if error_codes.len() > MAX_ERROR_CODES {
        return Err(ReportingError::InvalidFieldValue);
    }

    let ack_hash = compute_ack_hash(env, &payload);
    let id = compute_ack_id(env, &submission.id, received_at);

    let ack = SubmissionAcknowledgment {
        id,
        submission_id: submission.id.clone(),
        report_id: submission.report_id.clone(),
        reference_number,
        accepted,
        rejection_reason,
        error_codes,
        received_at,
        ack_hash,
    };

    // Audit trail event: acknowledgment received.
    let mut ctx = Bytes::new(env);
    ctx.extend_from_slice(if accepted { b"accepted=1" } else { b"accepted=0" });
    emit_audit_event(
        env,
        caller,
        "acknowledgment_ingested",
        &submission.id,
        &ctx,
        received_at,
    );

    Ok(ack)
}

// ─────────────────────────────────────────────────────────────────────────────
// Status transitions
// ─────────────────────────────────────────────────────────────────────────────

/// Apply a validated acknowledgment to a mutable report, updating its status.
///
/// Returns the `ReportAction` that was performed so callers can record
/// it in the audit trail.
pub fn apply_acknowledgment(
    env: &Env,
    caller: &Address,
    report: &mut RegulatoryReport,
    ack: &SubmissionAcknowledgment,
    now: u64,
) -> Result<ReportAction, ReportingError> {
    require_active_submitter(env, caller)?;
    apply_acknowledgment_unchecked(env, caller, report, ack, now)
}

/// `apply_acknowledgment` without the RBAC/auth check (see
/// `ingest_acknowledgment_unchecked`).
fn apply_acknowledgment_unchecked(
    env: &Env,
    caller: &Address,
    report: &mut RegulatoryReport,
    ack: &SubmissionAcknowledgment,
    now: u64,
) -> Result<ReportAction, ReportingError> {
    // First, transition to Acknowledged
    check_transition(report.status, ReportStatus::Acknowledged)?;
    report.status = ReportStatus::Acknowledged;
    report.updated_at = now;

    // Then, resolve to Accepted or Rejected
    let (next_status, action) = if ack.accepted {
        (ReportStatus::Accepted, ReportAction::Accepted)
    } else {
        (ReportStatus::Rejected, ReportAction::Rejected)
    };

    check_transition(report.status, next_status)?;
    report.status = next_status;
    report.updated_at = now;

    // Audit trail event: final resolution.
    let outcome = if ack.accepted {
        Bytes::from_slice(env, b"accepted=1")
    } else {
        Bytes::from_slice(env, b"accepted=0")
    };
    emit_audit_event(env, caller, "acknowledgment_applied", &report.id, &outcome, now);

    Ok(action)
}

/// Mark a report as overdue (deadline has passed without acceptance).
pub fn mark_overdue(
    env: &Env,
    caller: &Address,
    report: &mut RegulatoryReport,
    now: u64,
) -> Result<(), ReportingError> {
    require_active_submitter(env, caller)?;
    check_transition(report.status, ReportStatus::Overdue)?;
    report.status = ReportStatus::Overdue;
    report.updated_at = now;

    emit_audit_event(
        env,
        caller,
        "report_marked_overdue",
        &report.id,
        &Bytes::from_slice(env, b"overdue=1"),
        now,
    );
    Ok(())
}

/// Cancel a report manually.
pub fn cancel_report(
    env: &Env,
    caller: &Address,
    report: &mut RegulatoryReport,
    now: u64,
) -> Result<(), ReportingError> {
    require_active_submitter(env, caller)?;
    check_transition(report.status, ReportStatus::Cancelled)?;
    report.status = ReportStatus::Cancelled;
    report.updated_at = now;

    emit_audit_event(
        env,
        caller,
        "report_cancelled",
        &report.id,
        &Bytes::from_slice(env, b"cancelled=1"),
        now,
    );
    Ok(())
}

/// Transition a validated report to Submitted status.
pub fn mark_submitted(
    env: &Env,
    caller: &Address,
    report: &mut RegulatoryReport,
    now: u64,
) -> Result<(), ReportingError> {
    require_active_submitter(env, caller)?;
    check_transition(report.status, ReportStatus::Submitted)?;
    report.status = ReportStatus::Submitted;
    report.updated_at = now;

    emit_audit_event(
        env,
        caller,
        "report_marked_submitted",
        &report.id,
        &Bytes::from_slice(env, b"submitted=1"),
        now,
    );
    Ok(())
}

/// Transition a draft report to Validated status.
pub fn mark_validated(
    env: &Env,
    caller: &Address,
    report: &mut RegulatoryReport,
    now: u64,
) -> Result<(), ReportingError> {
    require_active_submitter(env, caller)?;
    check_transition(report.status, ReportStatus::Validated)?;
    report.status = ReportStatus::Validated;
    report.updated_at = now;

    emit_audit_event(
        env,
        caller,
        "report_marked_validated",
        &report.id,
        &Bytes::from_slice(env, b"validated=1"),
        now,
    );
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Deadline check
// ─────────────────────────────────────────────────────────────────────────────

/// Check whether the report's deadline has passed.
///
/// Returns `true` when the current time exceeds the deadline AND the report
/// has not yet been accepted or cancelled.
pub fn is_overdue(report: &RegulatoryReport, now: u64) -> bool {
    now > report.deadline && !report.status.is_terminal()
}

// ─────────────────────────────────────────────────────────────────────────────
// Retry scheduling
// ─────────────────────────────────────────────────────────────────────────────

/// Returns the next attempt number for a resubmission, or
/// `Err(MaxRetriesExceeded)` if the limit has been reached.
pub fn next_attempt(
    current_attempt: u32,
    config: &AuthorityConfig,
) -> Result<u32, ReportingError> {
    let next = current_attempt.checked_add(1).ok_or(ReportingError::MaxRetriesExceeded)?;
    if next > MAX_RETRY_ATTEMPTS || next > config.max_retries {
        Err(ReportingError::MaxRetriesExceeded)
    } else {
        Ok(next)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Storage keys, pagination, filtering and TTL management (#897 #896)
// ─────────────────────────────────────────────────────────────────────────────

/// Maximum number of index entries scanned per paginated read, bounding
/// on-chain CPU/storage reads so large datasets cannot exhaust the budget.
const SUBMISSION_PAGE_SCAN_CAP: u32 = 512;

/// Persistent storage keys for the submission tracker.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubmissionTrackerKey {
    /// RegulatorySubmission keyed by its content-addressed id.
    Submission(BytesN<32>),
    /// SubmissionAcknowledgment keyed by its id.
    Receipt(BytesN<32>),
    /// Last consumed submission nonce per submitter address (idempotency).
    Nonce(Address),
    /// Append-only ordered index: sequence u32 → submission id BytesN<32>.
    SubmissionIndex(u32),
    /// Total number of submissions recorded.
    SubmissionCount,
    /// Canonical (first-committed) acknowledgment id for a submission id.
    SubmissionAck(BytesN<32>),
    /// Stored RegulatoryReport keyed by report id.
    Report(BytesN<32>),
    /// Monotonic version counter for a stored report (optimistic concurrency).
    ReportVersion(BytesN<32>),
    /// Highest submission attempt number stored for a report id.
    LatestAttempt(BytesN<32>),
}

/// Multi-predicate filter for read queries over submissions.
///
/// This is a transient query parameter (never persisted), so it is a plain
/// Rust struct rather than a `#[contracttype]`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubmissionFilter {
    /// Optional authority filter.
    pub authority: Option<RegulatoryAuthority>,
    /// Optional submission status filter.
    pub status: Option<ReportStatus>,
    /// Optional report id filter.
    pub report_id: Option<BytesN<32>>,
    /// Only include submissions submitted at or after this timestamp.
    pub min_submitted_at: Option<u64>,
    /// Only include submissions submitted before this timestamp.
    pub max_submitted_at: Option<u64>,
}

/// Cursor-based pagination result.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmissionPage {
    /// Matching submissions for this page (at most `limit`).
    pub items: Vec<RegulatorySubmission>,
    /// Next starting index to continue pagination, or `None` when exhausted.
    pub next_cursor: Option<u32>,
}

/// Maximum submissions accepted by one `store_submissions_batch` call.
///
/// Each new submission writes two unique ledger entries (record + index slot)
/// and resubmissions a third (latest attempt); with the shared counter this
/// keeps a full batch well inside Soroban's per-invocation footprint limits
/// (the host rejects >200 written / >400 total entries).
pub const MAX_SUBMISSION_BATCH: u32 = 48;

/// Check whether `submission` may be stored.  Returns `Ok(true)` when it is
/// new, `Ok(false)` for an identical already-stored copy (idempotent no-op).
fn check_storable(env: &Env, submission: &RegulatorySubmission) -> Result<bool, ReportingError> {
    match env
        .storage()
        .persistent()
        .get::<_, RegulatorySubmission>(&SubmissionTrackerKey::Submission(submission.id.clone()))
    {
        None => Ok(true),
        Some(existing) if existing == *submission => Ok(false),
        Some(_) => Err(ReportingError::DuplicateSubmission),
    }
}

/// Write a new submission at index slot `index` (counter not touched).
fn insert_submission(env: &Env, submission: &RegulatorySubmission, index: u32) {
    let storage = env.storage().persistent();
    storage.set(&SubmissionTrackerKey::Submission(submission.id.clone()), submission);
    storage.set(&SubmissionTrackerKey::SubmissionIndex(index), &submission.id);

    // Attempt 1 is implied by the absence of the key, so first submissions
    // (the bulk of any batch) skip this write entirely.
    if submission.attempt > 1 {
        let latest_key = SubmissionTrackerKey::LatestAttempt(submission.report_id.clone());
        let latest: u32 = storage.get(&latest_key).unwrap_or(0);
        if submission.attempt > latest {
            storage.set(&latest_key, &submission.attempt);
        }
    }
}

fn submission_count(env: &Env) -> u32 {
    env.storage()
        .persistent()
        .get(&SubmissionTrackerKey::SubmissionCount)
        .unwrap_or(0)
}

/// Store a submission and append it to the ordered index.
///
/// Idempotent: re-storing an identical submission is a no-op (it is **not**
/// re-indexed), so two validators racing to persist the same deterministic
/// submission id cannot create duplicate index entries.  Storing a different
/// submission under an existing id fails with `DuplicateSubmission`.
pub fn store_submission(
    env: &Env,
    submission: &RegulatorySubmission,
) -> Result<(), ReportingError> {
    if !check_storable(env, submission)? {
        return Ok(());
    }
    let count = submission_count(env);
    insert_submission(env, submission, count);
    env.storage()
        .persistent()
        .set(&SubmissionTrackerKey::SubmissionCount, &(count + 1));
    Ok(())
}

/// Store up to `MAX_SUBMISSION_BATCH` submissions in one invocation.
///
/// All-or-nothing: every item is validated (size, in-batch duplicate ids,
/// conflicts with stored records) before the first write, so an error leaves
/// storage untouched.  Identical already-stored items are skipped exactly
/// as in `store_submission`.  The submission counter is read and written
/// once per batch instead of once per item.  Returns the number of newly
/// stored submissions.
pub fn store_submissions_batch(
    env: &Env,
    submissions: &Vec<RegulatorySubmission>,
) -> Result<u32, ReportingError> {
    let n = submissions.len();
    if n > MAX_SUBMISSION_BATCH {
        return Err(ReportingError::BatchTooLarge);
    }

    // Validation pass.  Ids are copied to a fixed stack buffer so in-batch
    // duplicate detection runs on guest memory, not host object compares.
    let mut ids = [[0u8; 32]; MAX_SUBMISSION_BATCH as usize];
    let mut fresh = [false; MAX_SUBMISSION_BATCH as usize];
    for (i, sub) in submissions.iter().enumerate() {
        let id = sub.id.to_array();
        if ids[..i].contains(&id) {
            return Err(ReportingError::DuplicateSubmission);
        }
        ids[i] = id;
        fresh[i] = check_storable(env, &sub)?;
    }

    // Commit pass.
    let start = submission_count(env);
    let mut next = start;
    for (i, sub) in submissions.iter().enumerate() {
        if fresh[i] {
            insert_submission(env, &sub, next);
            next += 1;
        }
    }
    if next != start {
        env.storage()
            .persistent()
            .set(&SubmissionTrackerKey::SubmissionCount, &next);
    }
    Ok(next - start)
}

/// Highest attempt number stored for `report_id` (0 if none).
pub fn latest_attempt(env: &Env, report_id: &BytesN<32>) -> u32 {
    env.storage()
        .persistent()
        .get(&SubmissionTrackerKey::LatestAttempt(report_id.clone()))
        .unwrap_or(0)
}

/// Retrieve a submission by id.
pub fn get_submission(env: &Env, id: &BytesN<32>) -> Option<RegulatorySubmission> {
    env.storage()
        .persistent()
        .get(&SubmissionTrackerKey::Submission(id.clone()))
}

/// Store an acknowledgment receipt.
pub fn store_receipt(env: &Env, receipt: &SubmissionAcknowledgment) {
    let key = SubmissionTrackerKey::Receipt(receipt.id.clone());
    env.storage().persistent().set(&key, receipt);
}

/// Retrieve an acknowledgment receipt by id.
pub fn get_receipt(env: &Env, id: &BytesN<32>) -> Option<SubmissionAcknowledgment> {
    env.storage()
        .persistent()
        .get(&SubmissionTrackerKey::Receipt(id.clone()))
}

/// Get the current (last consumed) nonce for a submitter.
pub fn get_nonce(env: &Env, submitter: &Address) -> u64 {
    env.storage()
        .persistent()
        .get(&SubmissionTrackerKey::Nonce(submitter.clone()))
        .unwrap_or(0)
}

/// Atomically increment and return the next nonce for a submitter.
/// Rejects replay when the supplied `expected` nonce does not match the
/// stored one, providing idempotent submission handling.
pub fn increment_nonce(
    env: &Env,
    submitter: &Address,
    expected: u64,
) -> Result<u64, ReportingError> {
    let current = get_nonce(env, submitter);
    if current != expected {
        return Err(ReportingError::NonceTooLow);
    }
    let next = current.checked_add(1).ok_or(ReportingError::NonceExhausted)?;
    env.storage()
        .persistent()
        .set(&SubmissionTrackerKey::Nonce(submitter.clone()), &next);
    Ok(next)
}

/// Return `true` when `submission` matches every predicate set in `filter`.
fn matches_filter(_env: &Env, submission: &RegulatorySubmission, filter: &SubmissionFilter) -> bool {
    if let Some(status) = filter.status {
        if submission.status != status {
            return false;
        }
    }
    if let Some(report_id) = &filter.report_id {
        if submission.report_id != *report_id {
            return false;
        }
    }
    if let Some(min_submitted_at) = filter.min_submitted_at {
        if submission.submitted_at < min_submitted_at {
            return false;
        }
    }
    if let Some(max_submitted_at) = filter.max_submitted_at {
        if submission.submitted_at >= max_submitted_at {
            return false;
        }
    }
    true
}

/// Cursor-based, filtered paginated read over submissions.
///
/// At most `limit` index entries are scanned per call, bounding storage reads
/// and CPU cost. `cursor` is the starting index (0-based); `next_cursor` in
/// the result is the index to resume from, or `None` when no more entries
/// remain.
pub fn list_submissions(
    env: &Env,
    filter: &SubmissionFilter,
    cursor: u32,
    limit: u32,
) -> SubmissionPage {
    let count: u32 = env
        .storage()
        .persistent()
        .get(&SubmissionTrackerKey::SubmissionCount)
        .unwrap_or(0);

    let start = cursor.min(count);
    let scan_cap = limit.min(SUBMISSION_PAGE_SCAN_CAP);
    let mut end = start.saturating_add(scan_cap);
    if end > count {
        end = count;
    }

    let mut items = Vec::new(env);
    let mut i = start;
    while i < end && items.len() < limit {
        // A missing index slot is skipped instead of probing storage with a
        // placeholder id (saves a wasted read per gap).
        if let Some(id) = env
            .storage()
            .persistent()
            .get::<_, BytesN<32>>(&SubmissionTrackerKey::SubmissionIndex(i))
        {
            if let Some(submission) = get_submission(env, &id) {
                if matches_filter(env, &submission, filter) {
                    items.push_back(submission);
                }
            }
        }
        i += 1;
    }

    let next_cursor = if end < count { Some(end) } else { None };

    SubmissionPage {
        items,
        next_cursor,
    }
}

/// Bump the TTL of a submission so it is not reclaimed by rent/expiry.
pub fn bump_submission_ttl(env: &Env, id: &BytesN<32>, threshold: u32, expires_to: u32) {
    let key = SubmissionTrackerKey::Submission(id.clone());
    env.storage().persistent().extend_ttl(&key, threshold, expires_to);
}

/// Bump the TTL of an acknowledgment receipt.
pub fn bump_receipt_ttl(env: &Env, id: &BytesN<32>, threshold: u32, expires_to: u32) {
    let key = SubmissionTrackerKey::Receipt(id.clone());
    env.storage().persistent().extend_ttl(&key, threshold, expires_to);
}

/// Bump the TTL of a submitter nonce record.
pub fn bump_nonce_ttl(env: &Env, submitter: &Address, threshold: u32, expires_to: u32) {
    let key = SubmissionTrackerKey::Nonce(submitter.clone());
    env.storage().persistent().extend_ttl(&key, threshold, expires_to);
}

// ─────────────────────────────────────────────────────────────────────────────
// Concurrency-safe attestation (race-free validator acknowledgments)
// ─────────────────────────────────────────────────────────────────────────────
//
// The pure transition helpers above operate on a caller-held copy of a
// report.  When several validators attest the same submission at once, each
// works from the same snapshot, so a naive read-modify-write lets both
// "win" (lost update / double transition) and lets them record conflicting
// outcomes under different ack ids (ack ids depend on `received_at`).
//
// The storage-backed API below closes that window:
//
// * every stored report carries a monotonic version; writers must present
//   the version they read (compare-and-swap) or get `StaleReportVersion`;
// * the first acknowledgment committed for a submission is canonical.  An
//   identical replay (same outcome + reference) is an idempotent no-op that
//   returns the canonical ack regardless of arrival order; a different
//   outcome is rejected with `ConflictingAcknowledgment`;
// * every check runs before the first storage write, so a failed attestation
//   leaves state untouched.

/// Result of a (possibly replayed) attestation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttestationOutcome {
    /// Canonical acknowledgment for the submission.
    pub ack: SubmissionAcknowledgment,
    /// Report action produced by the canonical acknowledgment.
    pub action: ReportAction,
    /// Report version after the call.
    pub version: u32,
    /// `true` when this call was an idempotent replay and changed nothing.
    pub replayed: bool,
    /// `true` when the ack was a late rejection of a superseded attempt: it
    /// was recorded for audit but did not change the report.
    pub superseded: bool,
}

/// Load a stored report together with its current version.
pub fn load_report(env: &Env, report_id: &BytesN<32>) -> Option<(RegulatoryReport, u32)> {
    let report: RegulatoryReport = env
        .storage()
        .persistent()
        .get(&SubmissionTrackerKey::Report(report_id.clone()))?;
    let version: u32 = env
        .storage()
        .persistent()
        .get(&SubmissionTrackerKey::ReportVersion(report_id.clone()))
        .unwrap_or(0);
    Some((report, version))
}

/// Persist `report` if its stored version still equals `expected_version`
/// (0 for a report that has never been stored).  Returns the new version.
pub fn save_report(
    env: &Env,
    report: &RegulatoryReport,
    expected_version: u32,
) -> Result<u32, ReportingError> {
    let version_key = SubmissionTrackerKey::ReportVersion(report.id.clone());
    let current: u32 = env.storage().persistent().get(&version_key).unwrap_or(0);
    if current != expected_version {
        return Err(ReportingError::StaleReportVersion);
    }
    let next = current
        .checked_add(1)
        .ok_or(ReportingError::StaleReportVersion)?;
    env.storage()
        .persistent()
        .set(&SubmissionTrackerKey::Report(report.id.clone()), report);
    env.storage().persistent().set(&version_key, &next);
    Ok(next)
}

/// Canonical acknowledgment recorded for `submission_id`, if any.
pub fn get_submission_ack(env: &Env, submission_id: &BytesN<32>) -> Option<SubmissionAcknowledgment> {
    let ack_id: BytesN<32> = env
        .storage()
        .persistent()
        .get(&SubmissionTrackerKey::SubmissionAck(submission_id.clone()))?;
    get_receipt(env, &ack_id)
}

fn action_for(accepted: bool) -> ReportAction {
    if accepted {
        ReportAction::Accepted
    } else {
        ReportAction::Rejected
    }
}

/// Atomically ingest and apply a validator's acknowledgment attestation.
///
/// `expected_version` is the report version the attesting validator observed.
/// See the section comment above for the race-safety guarantees.
#[allow(clippy::too_many_arguments)]
pub fn attest_acknowledgment(
    env: &Env,
    caller: &Address,
    report_id: &BytesN<32>,
    submission_id: &BytesN<32>,
    expected_version: u32,
    payload: Bytes,
    reference_number: Bytes,
    accepted: bool,
    rejection_reason: Bytes,
    error_codes: Vec<Bytes>,
    received_at: u64,
) -> Result<AttestationOutcome, ReportingError> {
    require_active_submitter(env, caller)?;

    let (mut report, version) =
        load_report(env, report_id).ok_or(ReportingError::ReportNotFound)?;
    let mut submission =
        get_submission(env, submission_id).ok_or(ReportingError::SubmissionNotFound)?;
    if submission.report_id != *report_id {
        return Err(ReportingError::AcknowledgmentOrphan);
    }

    // First-writer-wins: an ack already exists for this submission.
    if let Some(existing) = get_submission_ack(env, submission_id) {
        return if existing.accepted == accepted && existing.reference_number == reference_number {
            Ok(AttestationOutcome {
                action: action_for(existing.accepted),
                ack: existing,
                version,
                replayed: true,
                superseded: false,
            })
        } else {
            Err(ReportingError::ConflictingAcknowledgment)
        };
    }

    // Partition healing: a late rejection of an attempt that has since been
    // superseded by a resubmission must not knock the report out of the
    // newer attempt's lifecycle.  Record it for audit only.  Late
    // *acceptances* of older attempts still resolve the report.
    if !accepted && submission.attempt < latest_attempt(env, report_id) {
        let ack = ingest_acknowledgment_unchecked(
            env,
            caller,
            &submission,
            payload,
            reference_number,
            accepted,
            rejection_reason,
            error_codes,
            received_at,
        )?;
        record_ack(env, &mut submission, &ack, ReportStatus::Rejected);
        return Ok(AttestationOutcome {
            ack,
            action: ReportAction::Rejected,
            version,
            replayed: false,
            superseded: true,
        });
    }

    if version != expected_version {
        return Err(ReportingError::StaleReportVersion);
    }

    // Validate inputs and the full transition before any write.
    let ack = ingest_acknowledgment_unchecked(
        env,
        caller,
        &submission,
        payload,
        reference_number,
        accepted,
        rejection_reason,
        error_codes,
        received_at,
    )?;
    let action = apply_acknowledgment_unchecked(env, caller, &mut report, &ack, received_at)?;

    // Commit.
    record_ack(env, &mut submission, &ack, report.status);
    let version = save_report(env, &report, version)?;

    Ok(AttestationOutcome {
        ack,
        action,
        version,
        replayed: false,
        superseded: false,
    })
}

/// Persist `ack` as the canonical acknowledgment for `submission`.
fn record_ack(
    env: &Env,
    submission: &mut RegulatorySubmission,
    ack: &SubmissionAcknowledgment,
    status: ReportStatus,
) {
    submission.status = status;
    submission.reference_number = Some(ack.reference_number.clone());
    submission.retry_eligible = !ack.accepted && submission.retry_eligible;
    env.storage()
        .persistent()
        .set(&SubmissionTrackerKey::Submission(submission.id.clone()), submission);
    store_receipt(env, ack);
    env.storage()
        .persistent()
        .set(&SubmissionTrackerKey::SubmissionAck(submission.id.clone()), &ack.id);
}

// ─────────────────────────────────────────────────────────────────────────────
// Network-partition fault tolerance and recovery
// ─────────────────────────────────────────────────────────────────────────────
//
// If the path to the regulator (or between validators) partitions after a
// submission is dispatched, its acknowledgment may never arrive and the
// report stays in `Submitted`.  Recovery is deterministic and CAS-guarded:
//
// * `find_stalled_submissions` scans the index with a bounded budget for
//   latest-attempt submissions that are still unacknowledged after
//   `ack_timeout` seconds;
// * `recover_stalled_submission` resubmits with the next attempt number
//   (respecting `max_retries` and back-off), or marks the report `Overdue`
//   once its deadline has passed.  The superseded submission stays open, so
//   a late acceptance arriving after the partition heals is still honoured,
//   while a late rejection is quarantined (see `attest_acknowledgment`).

/// Page of stalled submission ids.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StalledPage {
    /// Ids of stalled submissions found in this page.
    pub ids: Vec<BytesN<32>>,
    /// Index to resume scanning from, or `None` when exhausted.
    pub next_cursor: Option<u32>,
}

/// What `recover_stalled_submission` did.
// Short-lived return value; boxing would need `alloc`, which the contract
// build deliberately does not link.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryOutcome {
    /// A new attempt was created and stored.
    Resubmitted(RegulatorySubmission),
    /// The deadline had passed; the report was marked `Overdue`.
    MarkedOverdue,
}

fn is_stalled(env: &Env, submission: &RegulatorySubmission, ack_timeout: u64, now: u64) -> bool {
    submission.status == ReportStatus::Submitted
        && now > submission.submitted_at.saturating_add(ack_timeout)
        && submission.attempt >= latest_attempt(env, &submission.report_id)
        && !env
            .storage()
            .persistent()
            .has(&SubmissionTrackerKey::SubmissionAck(submission.id.clone()))
}

/// Scan up to `limit` index entries (capped) from `cursor` for stalled
/// submissions.
pub fn find_stalled_submissions(
    env: &Env,
    ack_timeout: u64,
    now: u64,
    cursor: u32,
    limit: u32,
) -> StalledPage {
    let count = submission_count(env);
    let start = cursor.min(count);
    let end = start
        .saturating_add(limit.min(SUBMISSION_PAGE_SCAN_CAP))
        .min(count);

    let mut ids = Vec::new(env);
    for i in start..end {
        let Some(id) = env
            .storage()
            .persistent()
            .get::<_, BytesN<32>>(&SubmissionTrackerKey::SubmissionIndex(i))
        else {
            continue;
        };
        if let Some(sub) = get_submission(env, &id) {
            if is_stalled(env, &sub, ack_timeout, now) {
                ids.push_back(id);
            }
        }
    }
    StalledPage {
        ids,
        next_cursor: if end < count { Some(end) } else { None },
    }
}

/// Recover a submission whose acknowledgment was lost to a partition.
#[allow(clippy::too_many_arguments)]
pub fn recover_stalled_submission(
    env: &Env,
    caller: &Address,
    report_id: &BytesN<32>,
    submission_id: &BytesN<32>,
    config: &AuthorityConfig,
    ack_timeout: u64,
    expected_version: u32,
    now: u64,
) -> Result<RecoveryOutcome, ReportingError> {
    require_active_submitter(env, caller)?;

    let (mut report, version) =
        load_report(env, report_id).ok_or(ReportingError::ReportNotFound)?;
    if version != expected_version {
        return Err(ReportingError::StaleReportVersion);
    }
    let mut stalled =
        get_submission(env, submission_id).ok_or(ReportingError::SubmissionNotFound)?;
    if stalled.report_id != *report_id {
        return Err(ReportingError::AcknowledgmentOrphan);
    }
    if !is_stalled(env, &stalled, ack_timeout, now) {
        return Err(ReportingError::SubmissionNotStalled);
    }

    if now > report.deadline {
        check_transition(report.status, ReportStatus::Overdue)?;
        report.status = ReportStatus::Overdue;
        report.updated_at = now;
        save_report(env, &report, version)?;
        emit_audit_event(
            env,
            caller,
            "partition_overdue",
            report_id,
            &Bytes::from_slice(env, b"overdue=1"),
            now,
        );
        return Ok(RecoveryOutcome::MarkedOverdue);
    }

    // The report must still be awaiting this submission's outcome.
    if report.status != ReportStatus::Submitted {
        return Err(ReportingError::InvalidStatusTransition);
    }
    let attempt = next_attempt(stalled.attempt, config)?;
    let resubmission = create_submission_unchecked(env, caller, &report, attempt, config, now)?;

    // Commit.
    store_submission(env, &resubmission)?;
    stalled.retry_eligible = false;
    env.storage()
        .persistent()
        .set(&SubmissionTrackerKey::Submission(stalled.id.clone()), &stalled);
    report.updated_at = now;
    save_report(env, &report, version)?;
    emit_audit_event(
        env,
        caller,
        "partition_resubmit",
        &resubmission.id,
        &Bytes::from_slice(env, b"resubmitted=1"),
        now,
    );
    Ok(RecoveryOutcome::Resubmitted(resubmission))
}

// ─────────────────────────────────────────────────────────────────────────────
// Test support — contract context + RBAC fixtures
// ─────────────────────────────────────────────────────────────────────────────

/// Shared fixtures for tests that exercise RBAC-gated tracker functions.
///
/// RBAC state lives in persistent storage, which the Soroban host only exposes
/// inside a contract frame.  `setup()` registers an empty harness contract at a
/// fixed address and grants the generated caller the `Submitter` role; the
/// shims below re-enter that contract frame for every gated call so tests can
/// keep calling the tracker API directly.
#[cfg(test)]
pub(crate) mod test_support {
    extern crate std;

    use soroban_sdk::testutils::Address as _;
    use soroban_sdk::{contract, contractimpl, Address, Bytes, BytesN, Env, Vec};

    use crate::rbac::{RbacStorageKey, Role};
    use crate::regulatory_reporting::{
        AuthorityConfig, RegulatoryReport, RegulatorySubmission, ReportAction, ReportingError,
        SubmissionAcknowledgment,
    };

    /// Fixed strkey for the harness contract (`C` + 32 × 0xAA).
    const HARNESS_STRKEY: &str = "CCVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKVKUD2U";

    /// Test harness contract providing the storage frame for tracker tests.
    #[contract]
    pub struct TrackerHarness;

    #[contractimpl]
    impl TrackerHarness {}

    /// Address of the harness contract within `env`.
    pub fn harness(env: &Env) -> Address {
        Address::from_str(env, HARNESS_STRKEY)
    }

    /// Run `f` inside the harness contract frame.
    pub fn in_ctx<T>(env: &Env, f: impl FnOnce() -> T) -> T {
        env.as_contract(&harness(env), f)
    }

    /// Grant `who` the given RBAC role.
    pub fn grant(env: &Env, who: &Address, role: Role) {
        in_ctx(env, || {
            env.storage()
                .persistent()
                .set(&RbacStorageKey::Role(who.clone()), &role)
        });
    }

    /// Fresh env with mocked auth, the harness contract registered, and a
    /// caller holding the `Submitter` role.
    pub fn setup() -> (Env, Address) {
        let env = Env::default();
        env.mock_all_auths();
        env.register_at(&harness(&env), TrackerHarness, ());
        let caller = Address::generate(&env);
        grant(&env, &caller, Role::Submitter);
        (env, caller)
    }

    /// Test wrapper: run `super::create_submission` in the harness frame.
    pub fn create_submission(
        env: &Env,
        caller: &Address,
        report: &RegulatoryReport,
        attempt: u32,
        config: &AuthorityConfig,
        now: u64,
    ) -> Result<RegulatorySubmission, ReportingError> {
        in_ctx(env, || super::create_submission(env, caller, report, attempt, config, now))
    }

    /// Test wrapper: run `super::ingest_acknowledgment` in the harness frame.
    #[allow(clippy::too_many_arguments)]
    pub fn ingest_acknowledgment(
        env: &Env,
        caller: &Address,
        submission: &RegulatorySubmission,
        payload: Bytes,
        reference_number: Bytes,
        accepted: bool,
        rejection_reason: Bytes,
        error_codes: Vec<Bytes>,
        received_at: u64,
    ) -> Result<SubmissionAcknowledgment, ReportingError> {
        in_ctx(env, || {
            super::ingest_acknowledgment(
                env,
                caller,
                submission,
                payload,
                reference_number,
                accepted,
                rejection_reason,
                error_codes,
                received_at,
            )
        })
    }

    /// Test wrapper: run `super::apply_acknowledgment` in the harness frame.
    pub fn apply_acknowledgment(
        env: &Env,
        caller: &Address,
        report: &mut RegulatoryReport,
        ack: &SubmissionAcknowledgment,
        now: u64,
    ) -> Result<ReportAction, ReportingError> {
        in_ctx(env, || super::apply_acknowledgment(env, caller, report, ack, now))
    }

    /// Test wrapper: run the overdue transition in the harness frame.
    pub fn mark_overdue(
        env: &Env,
        caller: &Address,
        report: &mut RegulatoryReport,
        now: u64,
    ) -> Result<(), ReportingError> {
        in_ctx(env, || super::mark_overdue(env, caller, report, now))
    }

    /// Test wrapper: run the cancel transition in the harness frame.
    pub fn cancel_report(
        env: &Env,
        caller: &Address,
        report: &mut RegulatoryReport,
        now: u64,
    ) -> Result<(), ReportingError> {
        in_ctx(env, || super::cancel_report(env, caller, report, now))
    }

    /// Test wrapper: run the submitted transition in the harness frame.
    pub fn mark_submitted(
        env: &Env,
        caller: &Address,
        report: &mut RegulatoryReport,
        now: u64,
    ) -> Result<(), ReportingError> {
        in_ctx(env, || super::mark_submitted(env, caller, report, now))
    }

    /// Test wrapper: run the validated transition in the harness frame.
    pub fn mark_validated(
        env: &Env,
        caller: &Address,
        report: &mut RegulatoryReport,
        now: u64,
    ) -> Result<(), ReportingError> {
        in_ctx(env, || super::mark_validated(env, caller, report, now))
    }

    /// Persist a report as version 1 together with its submission.
    pub fn seed(env: &Env, report: &RegulatoryReport, submission: &RegulatorySubmission) {
        in_ctx(env, || {
            super::save_report(env, report, 0).unwrap();
            super::store_submission(env, submission).unwrap();
        });
    }

    /// Attest with a fixed payload; `reference` / `accepted` drive the outcome.
    #[allow(clippy::too_many_arguments)]
    pub fn attest(
        env: &Env,
        caller: &Address,
        report_id: &BytesN<32>,
        submission_id: &BytesN<32>,
        expected_version: u32,
        reference: &[u8],
        accepted: bool,
        received_at: u64,
    ) -> Result<super::AttestationOutcome, ReportingError> {
        in_ctx(env, || {
            super::attest_acknowledgment(
                env,
                caller,
                report_id,
                submission_id,
                expected_version,
                Bytes::from_slice(env, b"{}"),
                Bytes::from_slice(env, reference),
                accepted,
                Bytes::new(env),
                Vec::new(env),
                received_at,
            )
        })
    }

    /// Test wrapper: load a report in the harness frame.
    pub fn load_report(env: &Env, id: &BytesN<32>) -> Option<(RegulatoryReport, u32)> {
        in_ctx(env, || super::load_report(env, id))
    }

    /// Test wrapper: load a submission in the harness frame.
    pub fn get_submission(env: &Env, id: &BytesN<32>) -> Option<RegulatorySubmission> {
        in_ctx(env, || super::get_submission(env, id))
    }

    /// Test helper: mark `who` suspended in harness storage.
    pub fn suspend(env: &Env, who: &Address) {
        in_ctx(env, || {
            env.storage()
                .persistent()
                .set(&RbacStorageKey::Suspended(who.clone()), &true)
        });
    }

    /// Test wrapper: run stalled-submission recovery in the harness frame.
    #[allow(clippy::too_many_arguments)]
    pub fn recover(
        env: &Env,
        caller: &Address,
        report_id: &BytesN<32>,
        submission_id: &BytesN<32>,
        config: &AuthorityConfig,
        ack_timeout: u64,
        expected_version: u32,
        now: u64,
    ) -> Result<super::RecoveryOutcome, ReportingError> {
        in_ctx(env, || {
            super::recover_stalled_submission(
                env,
                caller,
                report_id,
                submission_id,
                config,
                ack_timeout,
                expected_version,
                now,
            )
        })
    }

    /// Test wrapper: collect all stalled submission IDs, paging internally.
    pub fn find_stalled(env: &Env, ack_timeout: u64, now: u64) -> std::vec::Vec<BytesN<32>> {
        in_ctx(env, || {
            let mut out = std::vec::Vec::new();
            let mut cursor = Some(0);
            while let Some(c) = cursor {
                let page = super::find_stalled_submissions(env, ack_timeout, now, c, 4);
                out.extend(page.ids.iter());
                cursor = page.next_cursor;
            }
            out
        })
    }

    /// Test wrapper: count stored submissions in the harness frame.
    pub fn submission_count(env: &Env) -> u32 {
        in_ctx(env, || super::submission_count(env))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use super::test_support::{
        apply_acknowledgment, cancel_report, create_submission, ingest_acknowledgment,
        mark_overdue, mark_submitted, mark_validated, setup,
    };
    use proptest::prelude::*;
    use soroban_sdk::testutils::Address as _;
    use soroban_sdk::{Address, Bytes, BytesN, Env, Vec};

    use crate::regulatory_reporting::{
        AuthorityConfig, RegulatoryAuthority, RegulatoryReport, ReportFormat, ReportStatus,
        ValidationResult,
    };

    fn dummy_config(env: &Env) -> AuthorityConfig {
        AuthorityConfig {
            authority: RegulatoryAuthority::FINRA,
            enabled: true,
            endpoint: Bytes::from_slice(env, b"https://finra.example/api"),
            credential_ref: Bytes::from_slice(env, b"cred-ref-001"),
            max_retries: 3,
            retry_delay_seconds: 60,
            exponential_backoff: true,
            retention_ledgers: 52_560,
        }
    }

    fn validated_report(env: &Env) -> RegulatoryReport {
        RegulatoryReport {
            id: BytesN::from_array(env, &[1u8; 32]),
            authority: RegulatoryAuthority::FINRA,
            format: ReportFormat::FinraOATS,
            entity: Address::generate(env),
            lei: Bytes::from_slice(env, b"HWUPKR0MPOU8LEYPWAT0"),
            period_start: 1_700_000_000,
            period_end:   1_700_086_400,
            deadline:     1_700_172_800,
            content: Bytes::from_slice(env, b"authority=FINRA\nmpid=TEST\n"),
            schema_version: 1,
            status: ReportStatus::Validated,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            last_validation: ValidationResult {
                passed: true,
                error_count: 0,
                warning_count: 0,
                errors: Vec::new(env),
                warnings: Vec::new(env),
                validated_at: 1_700_000_000,
            },
            prev_report_hash: BytesN::from_array(env, &[0u8; 32]),
            report_hash: BytesN::from_array(env, &[2u8; 32]),
            source_event_ids: Vec::new(env),
        }
    }

    // ── State machine transition guards ───────────────────────────────────

    #[test]
    fn test_draft_to_validated_allowed() {
        assert!(check_transition(ReportStatus::Draft, ReportStatus::Validated).is_ok());
    }

    #[test]
    fn test_draft_to_submitted_disallowed() {
        assert!(check_transition(ReportStatus::Draft, ReportStatus::Submitted).is_err());
    }

    #[test]
    fn test_validated_to_submitted_allowed() {
        assert!(check_transition(ReportStatus::Validated, ReportStatus::Submitted).is_ok());
    }

    #[test]
    fn test_submitted_to_acknowledged_allowed() {
        assert!(check_transition(ReportStatus::Submitted, ReportStatus::Acknowledged).is_ok());
    }

    #[test]
    fn test_accepted_to_anything_disallowed() {
        for next in [
            ReportStatus::Draft,
            ReportStatus::Validated,
            ReportStatus::Submitted,
            ReportStatus::Cancelled,
        ] {
            assert!(
                check_transition(ReportStatus::Accepted, next).is_err(),
                "Accepted should be terminal; transition to {:?} must be disallowed",
                next
            );
        }
    }

    #[test]
    fn test_rejected_to_submitted_allowed_for_retry() {
        assert!(check_transition(ReportStatus::Rejected, ReportStatus::Submitted).is_ok());
    }

    // ── Submission creation ───────────────────────────────────────────────

    #[test]
    fn test_create_first_submission_ok() {
        let (env, caller) = setup();
        let report = validated_report(&env);
        let config = dummy_config(&env);
        let sub = create_submission(&env, &caller, &report, 1, &config, 1_700_000_100).unwrap();
        assert_eq!(sub.attempt, 1);
        assert_eq!(sub.status, ReportStatus::Submitted);
        assert_eq!(sub.retry_after, 0); // first attempt has no delay
    }

    #[test]
    fn test_create_submission_after_deadline_fails() {
        let (env, caller) = setup();
        let report = validated_report(&env);
        let config = dummy_config(&env);
        let result = create_submission(&env, &caller, &report, 1, &config, 2_000_000_000); // past deadline
        assert!(matches!(result, Err(ReportingError::DeadlineExceeded)));
    }

    #[test]
    fn test_create_submission_max_retries_exceeded_fails() {
        let (env, caller) = setup();
        let report = validated_report(&env);
        let config = dummy_config(&env);
        let result = create_submission(&env, &caller, &report, 4, &config, 1_700_000_100); // attempt 4 > max 3
        assert!(matches!(result, Err(ReportingError::MaxRetriesExceeded)));
    }

    #[test]
    fn test_create_submission_disabled_authority_fails() {
        let (env, caller) = setup();
        let report = validated_report(&env);
        let mut config = dummy_config(&env);
        config.enabled = false;
        let result = create_submission(&env, &caller, &report, 1, &config, 1_700_000_100);
        assert!(matches!(result, Err(ReportingError::AuthorityDisabled)));
    }

    #[test]
    fn test_exponential_backoff_second_attempt() {
        let (env, caller) = setup();
        let report = validated_report(&env);
        let config = dummy_config(&env); // backoff=true, delay=60s
        let now = 1_700_000_100u64;
        let sub = create_submission(&env, &caller, &report, 2, &config, now).unwrap();
        // 2^(2-1) * 60 = 120 seconds
        assert_eq!(sub.retry_after, now + 120);
    }

    // ── Acknowledgment ingestion ──────────────────────────────────────────

    fn dummy_submission(env: &Env) -> RegulatorySubmission {
        RegulatorySubmission {
            id: BytesN::from_array(env, &[10u8; 32]),
            report_id: BytesN::from_array(env, &[1u8; 32]),
            attempt: 1,
            submitted_at: 1_700_000_100,
            endpoint: Bytes::from_slice(env, b"https://finra.example/api"),
            reference_number: None,
            response_code: 200,
            response_payload: Bytes::new(env),
            status: ReportStatus::Submitted,
            retry_eligible: true,
            retry_after: 0,
        }
    }

    #[test]
    fn test_ingest_acceptance_ok() {
        let (env, caller) = setup();
        let sub = dummy_submission(&env);
        let ack = ingest_acknowledgment(
            &env,
            &caller,
            &sub,
            Bytes::from_slice(&env, b"{}"),
            Bytes::from_slice(&env, b"REF-001"),
            true,
            Bytes::new(&env),
            Vec::new(&env),
            1_700_001_000,
        )
        .unwrap();
        assert!(ack.accepted);
        assert_eq!(ack.submission_id, sub.id);
    }

    #[test]
    fn test_ingest_rejection_ok() {
        let (env, caller) = setup();
        let sub = dummy_submission(&env);
        let mut error_codes = Vec::new(&env);
        error_codes.push_back(Bytes::from_slice(&env, b"ERR001"));
        let ack = ingest_acknowledgment(
            &env,
            &caller,
            &sub,
            Bytes::from_slice(&env, b"{\"status\":\"rejected\"}"),
            Bytes::from_slice(&env, b"REF-002"),
            false,
            Bytes::from_slice(&env, b"Missing required field"),
            error_codes,
            1_700_001_000,
        )
        .unwrap();
        assert!(!ack.accepted);
        assert_eq!(ack.error_codes.len(), 1);
    }

    #[test]
    fn test_ingest_missing_reference_fails() {
        let (env, caller) = setup();
        let sub = dummy_submission(&env);
        let result = ingest_acknowledgment(
            &env,
            &caller,
            &sub,
            Bytes::from_slice(&env, b"{}"),
            Bytes::new(&env), // empty reference
            true,
            Bytes::new(&env),
            Vec::new(&env),
            1_700_001_000,
        );
        assert!(matches!(result, Err(ReportingError::AcknowledgmentOrphan)));
    }

    // ── Apply acknowledgment / status transitions ─────────────────────────

    #[test]
    fn test_apply_acceptance_sets_accepted() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Submitted;

        let ack = SubmissionAcknowledgment {
            id: BytesN::from_array(&env, &[20u8; 32]),
            submission_id: BytesN::from_array(&env, &[10u8; 32]),
            report_id: report.id.clone(),
            reference_number: Bytes::from_slice(&env, b"REF-001"),
            accepted: true,
            rejection_reason: Bytes::new(&env),
            error_codes: Vec::new(&env),
            received_at: 1_700_001_000,
            ack_hash: BytesN::from_array(&env, &[3u8; 32]),
        };

        let action = apply_acknowledgment(&env, &caller, &mut report, &ack, 1_700_001_000).unwrap();
        assert_eq!(report.status, ReportStatus::Accepted);
        assert_eq!(action, ReportAction::Accepted);
    }

    #[test]
    fn test_apply_rejection_sets_rejected() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Submitted;

        let ack = SubmissionAcknowledgment {
            id: BytesN::from_array(&env, &[20u8; 32]),
            submission_id: BytesN::from_array(&env, &[10u8; 32]),
            report_id: report.id.clone(),
            reference_number: Bytes::from_slice(&env, b"REF-002"),
            accepted: false,
            rejection_reason: Bytes::from_slice(&env, b"Invalid LEI"),
            error_codes: Vec::new(&env),
            received_at: 1_700_001_000,
            ack_hash: BytesN::from_array(&env, &[3u8; 32]),
        };

        let action = apply_acknowledgment(&env, &caller, &mut report, &ack, 1_700_001_000).unwrap();
        assert_eq!(report.status, ReportStatus::Rejected);
        assert_eq!(action, ReportAction::Rejected);
    }

    // ── Overdue / cancel ──────────────────────────────────────────────────

    #[test]
    fn test_is_overdue_returns_true_past_deadline() {
        let env = Env::default();
        let report = validated_report(&env); // deadline = 1_700_172_800
        assert!(is_overdue(&report, 1_700_172_801));
    }

    #[test]
    fn test_is_overdue_returns_false_before_deadline() {
        let env = Env::default();
        let report = validated_report(&env);
        assert!(!is_overdue(&report, 1_700_000_100));
    }

    #[test]
    fn test_is_overdue_returns_false_when_accepted() {
        let env = Env::default();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Accepted;
        assert!(!is_overdue(&report, 2_000_000_000));
    }

    #[test]
    fn test_mark_overdue_transitions() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Submitted;
        mark_overdue(&env, &caller, &mut report, 1_700_200_000).unwrap();
        assert_eq!(report.status, ReportStatus::Overdue);
    }

    #[test]
    fn test_cancel_from_validated() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        cancel_report(&env, &caller, &mut report, 1_700_000_200).unwrap();
        assert_eq!(report.status, ReportStatus::Cancelled);
    }

    // ── Next attempt ──────────────────────────────────────────────────────

    #[test]
    fn test_next_attempt_within_limit() {
        let env = Env::default();
        let config = dummy_config(&env); // max_retries=3
        assert_eq!(next_attempt(1, &config).unwrap(), 2);
        assert_eq!(next_attempt(2, &config).unwrap(), 3);
    }

    #[test]
    fn test_next_attempt_exceeds_limit() {
        let env = Env::default();
        let config = dummy_config(&env);
        let result = next_attempt(3, &config); // 3+1=4 > max 3
        assert!(matches!(result, Err(ReportingError::MaxRetriesExceeded)));
    }

    // ── Submission ID determinism ─────────────────────────────────────────

    #[test]
    fn test_submission_ids_differ_by_attempt() {
        let env = Env::default();
        let report_id = BytesN::from_array(&env, &[5u8; 32]);
        let id1 = compute_submission_id(&env, &report_id, 1);
        let id2 = compute_submission_id(&env, &report_id, 2);
        assert_ne!(id1, id2);
    }

    // ════════════════════════════════════════════════════════════════════════════════
    // Property-based tests (proptest) — invariant & determinism guarantees
    // ════════════════════════════════════════════════════════════════════════════════

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(200))]

        /// Submission IDs are deterministic: same (report_id, attempt) always
        /// yields the same ID, and different attempts always differ.
        #[test]
        fn prop_submission_id_determinism(
            report_id_bytes in prop::array::uniform32(0u8..255),
            attempt1 in 1u32..10,
            attempt2 in 1u32..10,
        ) {
            let env = Env::default();
            let report_id = BytesN::from_array(&env, &report_id_bytes);
            let id1 = compute_submission_id(&env, &report_id, attempt1);
            let id1_again = compute_submission_id(&env, &report_id, attempt1);
            prop_assert_eq!(&id1, &id1_again);
            if attempt1 != attempt2 {
                let id2 = compute_submission_id(&env, &report_id, attempt2);
                prop_assert_ne!(id1, id2);
            }
        }

        /// Ack IDs are deterministic: same (submission_id, received_at) always
        /// yields the same ID.
        #[test]
        fn prop_ack_id_determinism(
            submission_id_bytes in prop::array::uniform32(0u8..255),
            received_at in 0u64..1_000_000,
        ) {
            let env = Env::default();
            let submission_id = BytesN::from_array(&env, &submission_id_bytes);
            let id1 = compute_ack_id(&env, &submission_id, received_at);
            let id1_again = compute_ack_id(&env, &submission_id, received_at);
            prop_assert_eq!(id1, id1_again);
        }

        /// Ack hash is deterministic: same payload always yields the same hash.
        #[test]
        fn prop_ack_hash_determinism(payload_bytes in prop::collection::vec(any::<u8>(), 0..64)) {
            let env = Env::default();
            let payload = Bytes::from_slice(&env, &payload_bytes);
            let hash1 = compute_ack_hash(&env, &payload);
            let hash1_again = compute_ack_hash(&env, &payload);
            prop_assert_eq!(hash1, hash1_again);
        }

        /// next_attempt is monotonic and bounded by max_retries.
        #[test]
        fn prop_next_attempt_bounds(
            current_attempt in 0u32..10,
            max_retries in 1u32..10,
        ) {
            let env = Env::default();
            let config = AuthorityConfig {
                authority: RegulatoryAuthority::FINRA,
                enabled: true,
                endpoint: Bytes::from_slice(&env, b"https://example/api"),
                credential_ref: Bytes::from_slice(&env, b"cred"),
                max_retries,
                retry_delay_seconds: 60,
                exponential_backoff: true,
                retention_ledgers: 52_560,
            };
            match next_attempt(current_attempt, &config) {
                Ok(next) => {
                    prop_assert_eq!(next, current_attempt + 1);
                    prop_assert!(next <= max_retries);
                }
                Err(ReportingError::MaxRetriesExceeded) => {
                    prop_assert!(current_attempt + 1 > max_retries);
                }
                _ => prop_assert!(false, "unexpected error variant"),
            }
        }

        /// is_overdue is monotonic in time: once overdue, always overdue
        /// (unless terminal).
        #[test]
        fn prop_is_overdue_monotonic(
            deadline in 1_000_000u64..2_000_000,
            now_before in 1u64..1_000_000,
            now_after in 2_000_000u64..3_000_000,
        ) {
            let env = Env::default();
            let report = validated_report(&env);
            // Override deadline to the generated value
            let mut report = report;
            report.deadline = deadline;
            prop_assert!(!is_overdue(&report, now_before));
            prop_assert!(is_overdue(&report, now_after));
        }

        /// Exponential backoff retry_after is always >= now and non-decreasing
        /// with attempt number.
        #[test]
        fn prop_backoff_monotonic(
            now in 1_000_000u64..2_000_000,
            attempt1 in 1u32..5,
            attempt2 in 1u32..5,
        ) {
            let (env, caller) = setup();
            let report = validated_report(&env);
            let config = dummy_config(&env);
            let sub1 = create_submission(&env, &caller, &report, attempt1, &config, now);
            let sub2 = create_submission(&env, &caller, &report, attempt2, &config, now);
            if let (Ok(s1), Ok(s2)) = (sub1, sub2) {
                if attempt2 > attempt1 && attempt1 > 1 {
                    prop_assert!(s2.retry_after >= s1.retry_after);
                }
                // retry_after is never before now
                if s1.attempt > 1 {
                    prop_assert!(s1.retry_after >= now);
                }
            }
        }
    }

    // ════════════════════════════════════════════════════════════════════════════════
    // Concurrency & reordering tests — interleaved submissions and acks
    // ════════════════════════════════════════════════════════════════════════════════

    /// Interleaved submissions for distinct reports never collide on IDs and
    /// each report's state machine evolves independently.
    #[test]
    fn test_interleaved_submissions_distinct_reports() {
        let (env, caller) = setup();
        let config = dummy_config(&env);

        let mut reports = Vec::new(&env);
        let mut submissions = Vec::new(&env);
        for i in 0..10u32 {
            let mut report = validated_report(&env);
            report.id = BytesN::from_array(&env, &[i as u8; 32]);
            report.status = ReportStatus::Validated;
            reports.push_back(report);

            let sub = create_submission(
                &env,
                &caller,
                &reports.get(i).unwrap(),
                1,
                &config,
                1_700_000_100 + u64::from(i),
            )
            .unwrap();
            submissions.push_back(sub);
        }

        // All submission IDs must be distinct (different report_ids).
        let mut seen_ids = Vec::new(&env);
        for i in 0..submissions.len() {
            let id = submissions.get(i).unwrap().id.clone();
            assert!(
                !seen_ids.iter().any(|existing| existing == id),
                "duplicate submission ID at index {i}"
            );
            seen_ids.push_back(id);
        }

        // Each submission retains its own report_id and attempt.
        for i in 0..submissions.len() {
            let sub = submissions.get(i).unwrap();
            let report = reports.get(i).unwrap();
            assert_eq!(sub.report_id, report.id);
            assert_eq!(sub.attempt, 1);
            assert_eq!(sub.status, ReportStatus::Submitted);
        }
    }

    /// Reordered acknowledgments for the same submission must be idempotent:
    /// ingesting the same ack twice yields identical ack objects, and applying
    /// the ack after the report is already terminal is a no-op / error.
    #[test]
    fn test_reordered_acknowledgments_idempotent() {
        let (env, caller) = setup();
        let sub = dummy_submission(&env);

        let ack1 = ingest_acknowledgment(
            &env,
            &caller,
            &sub,
            Bytes::from_slice(&env, b"{}"),
            Bytes::from_slice(&env, b"REF-001"),
            true,
            Bytes::new(&env),
            Vec::new(&env),
            1_700_001_000,
        )
        .unwrap();

        // Re-ingesting the identical ack produces an identical object (idempotent).
        let ack2 = ingest_acknowledgment(
            &env,
            &caller,
            &sub,
            Bytes::from_slice(&env, b"{}"),
            Bytes::from_slice(&env, b"REF-001"),
            true,
            Bytes::new(&env),
            Vec::new(&env),
            1_700_001_000,
        )
        .unwrap();
        assert_eq!(ack1.id, ack2.id);
        assert_eq!(ack1.ack_hash, ack2.ack_hash);
        assert_eq!(ack1.received_at, ack2.received_at);
    }

    /// An acknowledgment applied twice to the same report: second application
    /// must fail because the report is already terminal (Accepted/Rejected).
    #[test]
    fn test_duplicate_ack_application_rejected() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Submitted;

        let ack = SubmissionAcknowledgment {
            id: BytesN::from_array(&env, &[20u8; 32]),
            submission_id: BytesN::from_array(&env, &[10u8; 32]),
            report_id: report.id.clone(),
            reference_number: Bytes::from_slice(&env, b"REF-001"),
            accepted: true,
            rejection_reason: Bytes::new(&env),
            error_codes: Vec::new(&env),
            received_at: 1_700_001_000,
            ack_hash: BytesN::from_array(&env, &[3u8; 32]),
        };

        let action = apply_acknowledgment(&env, &caller, &mut report, &ack, 1_700_001_000).unwrap();
        assert_eq!(report.status, ReportStatus::Accepted);
        assert_eq!(action, ReportAction::Accepted);

        // Second application must fail (Accepted is terminal).
        let result = apply_acknowledgment(&env, &caller, &mut report, &ack, 1_700_002_000);
        assert!(result.is_err());
        assert_eq!(report.status, ReportStatus::Accepted);
    }

    /// Retry chain: rejection → resubmission → acceptance. Each resubmission
    /// increments attempt and produces a distinct submission ID.
    #[test]
    fn test_retry_chain_increments_attempt_and_id() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        let config = dummy_config(&env); // max_retries = 3

        // Attempt 1: submission
        let sub1 = create_submission(&env, &caller, &report, 1, &config, 1_700_000_100).unwrap();
        assert_eq!(sub1.attempt, 1);

        // Apply rejection → report becomes Rejected
        report.status = ReportStatus::Submitted;
        let ack_reject = SubmissionAcknowledgment {
            id: BytesN::from_array(&env, &[21u8; 32]),
            submission_id: sub1.id.clone(),
            report_id: report.id.clone(),
            reference_number: Bytes::from_slice(&env, b"REF-REJ"),
            accepted: false,
            rejection_reason: Bytes::from_slice(&env, b"rejected"),
            error_codes: Vec::new(&env),
            received_at: 1_700_002_000,
            ack_hash: BytesN::from_array(&env, &[4u8; 32]),
        };
        apply_acknowledgment(&env, &caller, &mut report, &ack_reject, 1_700_002_000).unwrap();
        assert_eq!(report.status, ReportStatus::Rejected);

        // Resubmit: attempt 2
        let sub2 = create_submission(&env, &caller, &report, 2, &config, 1_700_003_000).unwrap();
        assert_eq!(sub2.attempt, 2);
        assert_ne!(sub1.id, sub2.id);

        // Resubmit: attempt 3 (max_retries)
        let sub3 = create_submission(&env, &caller, &report, 3, &config, 1_700_004_000).unwrap();
        assert_eq!(sub3.attempt, 3);
        assert_ne!(sub2.id, sub3.id);

        // Attempt 4 exceeds max_retries → error
        let result = create_submission(&env, &caller, &report, 4, &config, 1_700_005_000);
        assert!(matches!(result, Err(ReportingError::MaxRetriesExceeded)));
    }

    /// Retry exhaustion: after max retries, next_attempt returns error and
    /// no further submission can be created.
    #[test]
    fn test_retry_exhaustion_terminal() {
        let env = Env::default();
        let config = dummy_config(&env); // max_retries = 3

        // `max_retries` bounds the attempt number, matching `create_submission`.
        assert_eq!(next_attempt(1, &config).unwrap(), 2);
        assert_eq!(next_attempt(2, &config).unwrap(), 3);
        assert!(matches!(
            next_attempt(3, &config),
            Err(ReportingError::MaxRetriesExceeded)
        ));
    }

    // ════════════════════════════════════════════════════════════════════════════════
    // Fault-injection tests — partial failures, deadline races, malformed input
    // ════════════════════════════════════════════════════════════════════════════════

    /// Submission created just before the deadline succeeds; one second after
    /// fails with DeadlineExceeded.
    #[test]
    fn test_deadline_race_boundary() {
        let (env, caller) = setup();
        let report = validated_report(&env); // deadline = 1_700_172_800
        let config = dummy_config(&env);

        // One second before deadline: OK.
        let ok = create_submission(&env, &caller, &report, 1, &config, 1_700_172_799);
        assert!(ok.is_ok());

        // Exactly at deadline: OK (now > deadline is the failure condition).
        let ok_at = create_submission(&env, &caller, &report, 1, &config, 1_700_172_800);
        assert!(ok_at.is_ok());

        // One second after deadline: DeadlineExceeded.
        let late = create_submission(&env, &caller, &report, 1, &config, 1_700_172_801);
        assert!(matches!(late, Err(ReportingError::DeadlineExceeded)));
    }

    /// Disabled authority blocks all submissions regardless of deadline/state.
    #[test]
    fn test_disabled_authority_blocks_all_attempts() {
        let (env, caller) = setup();
        let report = validated_report(&env);
        let mut config = dummy_config(&env);
        config.enabled = false;

        for attempt in 1..=4u32 {
            let result = create_submission(&env, &caller, &report, attempt, &config, 1_700_000_100);
            assert!(
                matches!(result, Err(ReportingError::AuthorityDisabled)),
                "attempt {attempt} should fail with AuthorityDisabled"
            );
        }
    }

    /// Malformed/missing reference number on ack ingestion → AcknowledgmentOrphan.
    #[test]
    fn test_malformed_ack_reference_rejected() {
        let (env, caller) = setup();
        let sub = dummy_submission(&env);

        // Empty reference.
        let result = ingest_acknowledgment(
            &env,
            &caller,
            &sub,
            Bytes::from_slice(&env, b"{}"),
            Bytes::new(&env),
            true,
            Bytes::new(&env),
            Vec::new(&env),
            1_700_001_000,
        );
        assert!(matches!(result, Err(ReportingError::AcknowledgmentOrphan)));

        // Non-Submitted / non-Acknowledged submission status → InvalidStatusTransition.
        let mut bad_sub = dummy_submission(&env);
        bad_sub.status = ReportStatus::Draft;
        let result = ingest_acknowledgment(
            &env,
            &caller,
            &bad_sub,
            Bytes::from_slice(&env, b"{}"),
            Bytes::from_slice(&env, b"REF-001"),
            true,
            Bytes::new(&env),
            Vec::new(&env),
            1_700_001_000,
        );
        assert!(
            matches!(result, Err(ReportingError::InvalidStatusTransition)),
            "Draft status should be rejected"
        );
    }

    /// Terminal states cannot transition to any other state (invariant).
    #[test]
    fn test_terminal_states_are_irreversible() {
        let terminal_states = [
            ReportStatus::Accepted,
            ReportStatus::Cancelled,
            ReportStatus::Overdue,
        ];
        for current in terminal_states {
            for next in [
                ReportStatus::Draft,
                ReportStatus::Validated,
                ReportStatus::Submitted,
                ReportStatus::Acknowledged,
                ReportStatus::Rejected,
            ] {
                assert!(
                    check_transition(current, next).is_err(),
                    "{current:?} → {next:?} must be disallowed"
                );
            }
        }
    }

    /// Overdue marking is idempotent-ish: once Overdue (terminal), cannot be
    /// marked overdue again or transition elsewhere.
    #[test]
    fn test_overdue_terminal_invariant() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Submitted;
        mark_overdue(&env, &caller, &mut report, 1_700_200_000).unwrap();
        assert_eq!(report.status, ReportStatus::Overdue);

        // Cannot cancel an overdue (terminal) report.
        assert!(cancel_report(&env, &caller, &mut report, 1_700_300_000).is_err());
        // Cannot mark overdue again.
        assert!(mark_overdue(&env, &caller, &mut report, 1_700_400_000).is_err());
        // is_overdue returns false for terminal state.
        assert!(!is_overdue(&report, 2_000_000_000));
    }

    /// apply_acknowledgment preserves report_id and submission_id linkage.
    #[test]
    fn test_apply_ack_preserves_linkage() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Submitted;

        let ack = SubmissionAcknowledgment {
            id: BytesN::from_array(&env, &[20u8; 32]),
            submission_id: BytesN::from_array(&env, &[10u8; 32]),
            report_id: report.id.clone(),
            reference_number: Bytes::from_slice(&env, b"REF-001"),
            accepted: false,
            rejection_reason: Bytes::from_slice(&env, b"Bad LEI"),
            error_codes: Vec::new(&env),
            received_at: 1_700_001_000,
            ack_hash: BytesN::from_array(&env, &[3u8; 32]),
        };

        let action = apply_acknowledgment(&env, &caller, &mut report, &ack, 1_700_001_000).unwrap();
        assert_eq!(report.status, ReportStatus::Rejected);
        assert_eq!(action, ReportAction::Rejected);
        assert_eq!(report.updated_at, 1_700_001_000);
    }

    /// compute_submission_id is collision-resistant across report IDs and
    /// attempts (no two distinct inputs collide in the tested space).
    #[test]
    fn test_submission_id_collision_resistance_sample() {
        let env = Env::default();
        let mut seen: Vec<BytesN<32>> = Vec::new(&env);
        for report_byte in 0u8..16u8 {
            for attempt in 1u32..5u32 {
                let report_id = BytesN::from_array(&env, &[report_byte; 32]);
                let id = compute_submission_id(&env, &report_id, attempt);
                assert!(
                    !seen.iter().any(|existing| existing == id),
                    "collision for report_byte={report_byte}, attempt={attempt}"
                );
                seen.push_back(id);
            }
        }
    }

    /// mark_validated and mark_submitted are valid sequential transitions.
    #[test]
    fn test_draft_validated_submitted_sequence() {
        let (env, caller) = setup();
        let mut report = validated_report(&env);
        report.status = ReportStatus::Draft;

        mark_validated(&env, &caller, &mut report, 1_700_000_100).unwrap();
        assert_eq!(report.status, ReportStatus::Validated);

        mark_submitted(&env, &caller, &mut report, 1_700_000_200).unwrap();
        assert_eq!(report.status, ReportStatus::Submitted);

        // Draft → Submitted directly must fail.
        let mut report2 = validated_report(&env);
        report2.status = ReportStatus::Draft;
        assert!(mark_submitted(&env, &caller, &mut report2, 1_700_000_200).is_err());
    }

    /// cancel_report works from any non-terminal state.
    #[test]
    fn test_cancel_from_any_non_terminal_state() {
        let (env, caller) = setup();
        let non_terminal = [
            ReportStatus::Draft,
            ReportStatus::Validated,
            ReportStatus::Submitted,
            ReportStatus::Acknowledged,
            ReportStatus::Rejected,
        ];
        for status in non_terminal {
            let mut report = validated_report(&env);
            report.status = status;
            assert!(
                cancel_report(&env, &caller, &mut report, 1_700_000_500).is_ok(),
                "cancel from {status:?} should succeed"
            );
            assert_eq!(report.status, ReportStatus::Cancelled);
        }
    }

    // ════════════════════════════════════════════════════════════════════════════════
    // Race-condition tests — simultaneous validator attestations
    // ════════════════════════════════════════════════════════════════════════════════

    use super::test_support::{attest, get_submission, load_report, seed, submission_count};

    /// A Submitted report plus its attempt-1 submission, persisted at version 1.
    fn seeded(env: &Env, caller: &Address) -> (BytesN<32>, BytesN<32>) {
        let mut report = validated_report(env);
        let sub = create_submission(env, caller, &report, 1, &dummy_config(env), 1_700_000_100).unwrap();
        report.status = ReportStatus::Submitted;
        seed(env, &report, &sub);
        (report.id, sub.id)
    }

    #[test]
    fn test_race_two_validators_same_snapshot_one_commits() {
        let (env, v1) = setup();
        let v2 = Address::generate(&env);
        super::test_support::grant(&env, &v2, crate::rbac::Role::Submitter);
        let (rid, sid) = seeded(&env, &v1);

        // Both observed version 1; v1 commits first.
        let a = attest(&env, &v1, &rid, &sid, 1, b"REF-1", true, 1_700_001_000).unwrap();
        assert!(!a.replayed);
        assert_eq!(a.version, 2);

        // v2 attests the same outcome from a later clock: idempotent replay that
        // returns the canonical ack, not a second transition.
        let b = attest(&env, &v2, &rid, &sid, 1, b"REF-1", true, 1_700_001_005).unwrap();
        assert!(b.replayed);
        assert_eq!(b.ack, a.ack);
        assert_eq!(b.version, 2);

        let (report, version) = load_report(&env, &rid).unwrap();
        assert_eq!(report.status, ReportStatus::Accepted);
        assert_eq!(version, 2);
    }

    #[test]
    fn test_race_conflicting_attestation_rejected_without_mutation() {
        let (env, v1) = setup();
        let (rid, sid) = seeded(&env, &v1);
        attest(&env, &v1, &rid, &sid, 1, b"REF-1", true, 1_700_001_000).unwrap();
        let before = load_report(&env, &rid).unwrap();

        // Equivocation: same submission, opposite outcome.
        let r = attest(&env, &v1, &rid, &sid, 2, b"REF-1", false, 1_700_001_001);
        assert_eq!(r, Err(ReportingError::ConflictingAcknowledgment));
        // Different reference for the same outcome is also a conflict.
        let r = attest(&env, &v1, &rid, &sid, 2, b"REF-X", true, 1_700_001_001);
        assert_eq!(r, Err(ReportingError::ConflictingAcknowledgment));

        assert_eq!(load_report(&env, &rid).unwrap(), before);
    }

    #[test]
    fn test_race_stale_version_rejected_without_mutation() {
        let (env, v1) = setup();
        let (rid, sid) = seeded(&env, &v1);
        let before = load_report(&env, &rid).unwrap();
        let r = attest(&env, &v1, &rid, &sid, 0, b"REF-1", true, 1_700_001_000);
        assert_eq!(r, Err(ReportingError::StaleReportVersion));
        assert_eq!(load_report(&env, &rid).unwrap(), before);
        assert_eq!(get_submission(&env, &sid).unwrap().status, ReportStatus::Submitted);
    }

    #[test]
    fn test_race_outcome_independent_of_arrival_order() {
        // Two identical attestations with different clocks, in both orders,
        // converge on the same canonical state.
        let mut finals = std::vec::Vec::new();
        for order in [[1_700_001_000u64, 1_700_001_009], [1_700_001_009, 1_700_001_000]] {
            let (env, v) = setup();
            let (rid, sid) = seeded(&env, &v);
            for t in order {
                attest(&env, &v, &rid, &sid, 1, b"REF-1", false, t).unwrap();
            }
            let (report, version) = load_report(&env, &rid).unwrap();
            finals.push((report.status, version, get_submission(&env, &sid).unwrap().status));
        }
        assert_eq!(finals[0], finals[1]);
        assert_eq!(finals[0].0, ReportStatus::Rejected);
    }

    #[test]
    fn test_race_orphan_submission_rejected() {
        let (env, v) = setup();
        let (rid, _) = seeded(&env, &v);
        let mut other = validated_report(&env);
        other.id = BytesN::from_array(&env, &[9u8; 32]);
        let foreign = create_submission(&env, &v, &other, 1, &dummy_config(&env), 1_700_000_100).unwrap();
        super::test_support::in_ctx(&env, || store_submission(&env, &foreign).unwrap());
        let r = attest(&env, &v, &rid, &foreign.id, 1, b"REF-1", true, 1_700_001_000);
        assert_eq!(r, Err(ReportingError::AcknowledgmentOrphan));
    }

    #[test]
    fn test_race_duplicate_store_is_idempotent() {
        let (env, v) = setup();
        let report = validated_report(&env);
        let sub = create_submission(&env, &v, &report, 1, &dummy_config(&env), 1_700_000_100).unwrap();
        super::test_support::in_ctx(&env, || {
            store_submission(&env, &sub).unwrap();
            store_submission(&env, &sub).unwrap();
            let mut tampered = sub.clone();
            tampered.attempt = 2;
            assert_eq!(store_submission(&env, &tampered), Err(ReportingError::DuplicateSubmission));
        });
        assert_eq!(submission_count(&env), 1);
    }

    #[test]
    fn test_race_unauthorized_validator_cannot_attest() {
        let (env, v) = setup();
        let (rid, sid) = seeded(&env, &v);
        let outsider = Address::generate(&env);
        let r = attest(&env, &outsider, &rid, &sid, 1, b"REF-1", true, 1_700_001_000);
        assert_eq!(r, Err(ReportingError::UnauthorizedEntity));
        assert_eq!(load_report(&env, &rid).unwrap().1, 1);
    }

    // ════════════════════════════════════════════════════════════════════════════════
    // Network-partition fault tolerance & recovery
    // ════════════════════════════════════════════════════════════════════════════════

    use super::test_support::{find_stalled, recover};

    const ACK_TIMEOUT: u64 = 3_600;

    #[test]
    fn test_partition_stalled_submission_detected_after_timeout() {
        let (env, v) = setup();
        let (_, sid) = seeded(&env, &v); // submitted_at = 1_700_000_100
        assert!(find_stalled(&env, ACK_TIMEOUT, 1_700_000_100 + ACK_TIMEOUT).is_empty());
        assert_eq!(find_stalled(&env, ACK_TIMEOUT, 1_700_000_101 + ACK_TIMEOUT), [sid]);
    }

    #[test]
    fn test_partition_acknowledged_submission_not_stalled() {
        let (env, v) = setup();
        let (rid, sid) = seeded(&env, &v);
        attest(&env, &v, &rid, &sid, 1, b"REF-1", true, 1_700_000_200).unwrap();
        assert!(find_stalled(&env, ACK_TIMEOUT, 1_700_100_000).is_empty());
        let r = recover(&env, &v, &rid, &sid, &dummy_config(&env), ACK_TIMEOUT, 2, 1_700_100_000);
        assert_eq!(r, Err(ReportingError::SubmissionNotStalled));
    }

    #[test]
    fn test_partition_recovery_resubmits_next_attempt() {
        let (env, v) = setup();
        let (rid, sid) = seeded(&env, &v);
        let now = 1_700_010_000;
        let out = recover(&env, &v, &rid, &sid, &dummy_config(&env), ACK_TIMEOUT, 1, now).unwrap();
        let RecoveryOutcome::Resubmitted(sub2) = out else { panic!("expected resubmission") };
        assert_eq!(sub2.attempt, 2);
        assert_eq!(sub2.id, compute_submission_id(&env, &rid, 2));
        assert!(sub2.retry_after >= now);
        assert!(!get_submission(&env, &sid).unwrap().retry_eligible);
        let (report, version) = load_report(&env, &rid).unwrap();
        assert_eq!((report.status, version), (ReportStatus::Submitted, 2));

        // The superseded attempt is no longer "stalled"; only the new one can be.
        assert_eq!(find_stalled(&env, ACK_TIMEOUT, now + ACK_TIMEOUT + 1), [sub2.id]);
        // A second recoverer working from the old snapshot loses the CAS.
        let r = recover(&env, &v, &rid, &sid, &dummy_config(&env), ACK_TIMEOUT, 1, now);
        assert_eq!(r, Err(ReportingError::StaleReportVersion));
    }

    #[test]
    fn test_partition_recovery_past_deadline_marks_overdue() {
        let (env, v) = setup();
        let (rid, sid) = seeded(&env, &v); // deadline = 1_700_172_800
        let out = recover(&env, &v, &rid, &sid, &dummy_config(&env), ACK_TIMEOUT, 1, 1_700_172_801).unwrap();
        assert_eq!(out, RecoveryOutcome::MarkedOverdue);
        assert_eq!(load_report(&env, &rid).unwrap().0.status, ReportStatus::Overdue);
    }

    #[test]
    fn test_partition_recovery_respects_max_retries() {
        let (env, v) = setup();
        let (rid, mut sid) = seeded(&env, &v);
        let config = dummy_config(&env); // max_retries = 3
        let mut version = 1;
        let mut now = 1_700_010_000;
        for _ in 0..2 {
            let RecoveryOutcome::Resubmitted(s) =
                recover(&env, &v, &rid, &sid, &config, ACK_TIMEOUT, version, now).unwrap()
            else {
                panic!("expected resubmission")
            };
            sid = s.id;
            version += 1;
            now += ACK_TIMEOUT * 2;
        }
        let before = load_report(&env, &rid).unwrap();
        let r = recover(&env, &v, &rid, &sid, &config, ACK_TIMEOUT, version, now);
        assert_eq!(r, Err(ReportingError::MaxRetriesExceeded));
        assert_eq!(load_report(&env, &rid).unwrap(), before);
    }

    #[test]
    fn test_partition_heal_late_rejection_of_superseded_attempt_quarantined() {
        let (env, v) = setup();
        let (rid, sid1) = seeded(&env, &v);
        let RecoveryOutcome::Resubmitted(sub2) =
            recover(&env, &v, &rid, &sid1, &dummy_config(&env), ACK_TIMEOUT, 1, 1_700_010_000).unwrap()
        else {
            panic!("expected resubmission")
        };

        // Partition heals: the stale attempt-1 rejection finally arrives.
        let late = attest(&env, &v, &rid, &sid1, 2, b"REF-OLD", false, 1_700_011_000).unwrap();
        assert!(late.superseded);
        let (report, version) = load_report(&env, &rid).unwrap();
        assert_eq!((report.status, version), (ReportStatus::Submitted, 2));
        assert_eq!(get_submission(&env, &sid1).unwrap().status, ReportStatus::Rejected);

        // The live attempt still resolves normally.
        let ok = attest(&env, &v, &rid, &sub2.id, 2, b"REF-NEW", true, 1_700_012_000).unwrap();
        assert_eq!(ok.action, ReportAction::Accepted);
        assert_eq!(load_report(&env, &rid).unwrap().0.status, ReportStatus::Accepted);
    }

    #[test]
    fn test_partition_heal_late_acceptance_of_superseded_attempt_honoured() {
        let (env, v) = setup();
        let (rid, sid1) = seeded(&env, &v);
        let RecoveryOutcome::Resubmitted(sub2) =
            recover(&env, &v, &rid, &sid1, &dummy_config(&env), ACK_TIMEOUT, 1, 1_700_010_000).unwrap()
        else {
            panic!("expected resubmission")
        };
        // The regulator had in fact accepted attempt 1.
        let late = attest(&env, &v, &rid, &sid1, 2, b"REF-OLD", true, 1_700_011_000).unwrap();
        assert!(!late.superseded);
        assert_eq!(load_report(&env, &rid).unwrap().0.status, ReportStatus::Accepted);
        // The duplicate acceptance of attempt 2 cannot re-transition a terminal report.
        let r = attest(&env, &v, &rid, &sub2.id, 3, b"REF-NEW", true, 1_700_012_000);
        assert_eq!(r, Err(ReportingError::InvalidStatusTransition));
    }

    #[test]
    fn test_partition_recovery_requires_active_submitter() {
        let (env, v) = setup();
        let (rid, sid) = seeded(&env, &v);
        super::test_support::suspend(&env, &v);
        let r = recover(&env, &v, &rid, &sid, &dummy_config(&env), ACK_TIMEOUT, 1, 1_700_010_000);
        assert_eq!(r, Err(ReportingError::UnauthorizedEntity));
    }

    // ════════════════════════════════════════════════════════════════════════════════
    // Large-batch CPU / memory optimisation
    // ════════════════════════════════════════════════════════════════════════════════

    use super::test_support::in_ctx;

    fn batch(env: &Env, n: u32, tag: u8) -> Vec<RegulatorySubmission> {
        let mut out = Vec::new(env);
        for i in 0..n {
            let mut rid = [tag; 32];
            rid[..4].copy_from_slice(&i.to_le_bytes());
            let report_id = BytesN::from_array(env, &rid);
            let mut sub = dummy_submission(env);
            sub.id = compute_submission_id(env, &report_id, 1);
            sub.report_id = report_id;
            out.push_back(sub);
        }
        out
    }

    #[test]
    fn test_batch_store_matches_sequential_store() {
        let (env_a, _) = setup();
        let (env_b, _) = setup();
        let subs_a = batch(&env_a, 20, 1);
        let subs_b = batch(&env_b, 20, 1);
        assert_eq!(in_ctx(&env_a, || store_submissions_batch(&env_a, &subs_a)), Ok(20));
        in_ctx(&env_b, || subs_b.iter().for_each(|s| store_submission(&env_b, &s).unwrap()));

        let page_a = in_ctx(&env_a, || list_submissions(&env_a, &SubmissionFilter::default(), 0, 50));
        let page_b = in_ctx(&env_b, || list_submissions(&env_b, &SubmissionFilter::default(), 0, 50));
        assert_eq!(page_a.items, page_b.items);
        assert_eq!(page_a.items.len(), 20);
    }

    #[test]
    fn test_batch_store_is_idempotent_and_all_or_nothing() {
        let (env, _) = setup();
        let subs = batch(&env, 10, 2);
        in_ctx(&env, || {
            assert_eq!(store_submissions_batch(&env, &subs), Ok(10));
            // Replaying the same batch stores nothing new.
            assert_eq!(store_submissions_batch(&env, &subs), Ok(0));

            // A batch with one conflicting item writes nothing at all.
            let mut mixed = batch(&env, 5, 3);
            let mut conflict = subs.get(0).unwrap();
            conflict.endpoint = Bytes::from_slice(&env, b"https://evil.example");
            mixed.push_back(conflict);
            assert_eq!(store_submissions_batch(&env, &mixed), Err(ReportingError::DuplicateSubmission));

            // In-batch duplicate ids are rejected before any write.
            let mut dup = batch(&env, 3, 4);
            dup.push_back(dup.get(1).unwrap());
            assert_eq!(store_submissions_batch(&env, &dup), Err(ReportingError::DuplicateSubmission));

            assert_eq!(
                store_submissions_batch(&env, &batch(&env, MAX_SUBMISSION_BATCH + 1, 5)),
                Err(ReportingError::BatchTooLarge)
            );
        });
        assert_eq!(super::test_support::submission_count(&env), 10);
    }

    #[test]
    fn test_max_batch_fits_invocation_footprint() {
        // A full batch must stay within Soroban's per-invocation ledger-entry
        // limits (the host panics if exceeded).
        let (env, _) = setup();
        let subs = batch(&env, MAX_SUBMISSION_BATCH, 6);
        assert_eq!(in_ctx(&env, || store_submissions_batch(&env, &subs)), Ok(MAX_SUBMISSION_BATCH));
    }

    #[test]
    fn test_batch_store_cheaper_than_sequential() {
        let (env_a, _) = setup();
        let (env_b, _) = setup();
        let subs_a = batch(&env_a, 40, 7);
        let subs_b = batch(&env_b, 40, 7);

        env_a.cost_estimate().budget().reset_unlimited();
        in_ctx(&env_a, || store_submissions_batch(&env_a, &subs_a).unwrap());
        let batched = env_a.cost_estimate().budget().cpu_instruction_cost();

        env_b.cost_estimate().budget().reset_unlimited();
        in_ctx(&env_b, || subs_b.iter().for_each(|s| store_submission(&env_b, &s).unwrap()));
        let sequential = env_b.cost_estimate().budget().cpu_instruction_cost();

        assert!(batched < sequential, "batched={batched} sequential={sequential}");
    }

    #[test]
    fn test_submission_and_ack_ids_match_legacy_encoding() {
        let env = Env::default();
        let id = BytesN::from_array(&env, &[0x5Au8; 32]);
        for n in [0u32, 1, 7, u32::MAX] {
            let mut legacy = Bytes::new(&env);
            legacy.append(&id.to_bytes());
            legacy.extend_from_array(&n.to_le_bytes());
            assert_eq!(compute_submission_id(&env, &id, n), env.crypto().sha256(&legacy).to_bytes());

            let mut legacy = Bytes::new(&env);
            legacy.append(&id.to_bytes());
            legacy.extend_from_array(&u64::from(n).to_le_bytes());
            assert_eq!(compute_ack_id(&env, &id, u64::from(n)), env.crypto().sha256(&legacy).to_bytes());
        }
    }
}
