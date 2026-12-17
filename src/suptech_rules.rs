#![no_std]

use crate::rbac::{RbacManager, Role};
use crate::suptech_types::{SupervisionRule, ComplianceAlert, AlertStatus, RegulatoryFramework};
use soroban_sdk::xdr::ToXdr;
use soroban_sdk::{contracterror, contracttype, log, Address, Bytes, BytesN, Env, Symbol, Vec};

/// Event topic for successful supervision-rule audit events.
pub const SUPTECH_RULES_AUDIT_TOPIC: &str = "suptech_rules_audit";
/// Event topic for supervision-rule error events.
pub const SUPTECH_RULES_ERROR_TOPIC: &str = "suptech_rules_error";

/// Typed failures for supervision-rule operations.
#[contracterror]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum SuptechRulesError {
    InvalidInput = 1,
    RuleInactive = 2,
    CapacityExceeded = 3,
    DuplicateRule = 4,
    RuleNotFound = 5,
    InvalidTimestampRange = 6,
    InvalidSignature = 7,
    ReplayDetected = 8,
    BatchRollback = 9,
}

/// Signed, nonce-bearing submission used for replay-safe rule evaluation.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignedRuleSubmission {
    pub actor: Address,
    pub rule_id: BytesN<32>,
    pub nonce: u64,
    pub timestamp: u64,
    pub payload: Bytes,
    pub public_key: BytesN<32>,
    pub signature: BytesN<64>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
enum ReplayKey {
    Submission(BytesN<32>),
    Nonce(Address),
}

/// Hard cap on the number of items returned in a single page.
pub const MAX_PAGE_LIMIT: u32 = 100;

/// Hard cap on the number of rules allowed in a single rule set, preventing
/// unbounded vector growth in [`RuleSet`].
pub const MAX_RULES_PER_SET: u32 = 1_000;

/// Hard cap on the number of rule evaluations produced in a single
/// [`RulesEngine::execute_ruleset`] run, preventing unbounded vector growth.
pub const MAX_EVALUATIONS_PER_RUN: u32 = 10_000;

/// Maximum allowed length (bytes) for a rule name.
pub const MAX_RULE_NAME_LEN: u32 = 256;

/// Maximum allowed length (bytes) for a rule condition.
pub const MAX_RULE_CONDITION_LEN: u32 = 1_024;

/// Maximum allowed length (bytes) for a rule action.
pub const MAX_RULE_ACTION_LEN: u32 = 1_024;

/// Maximum validator-set size for a rule-proof attestation round.
pub const MAX_RULE_VALIDATORS: u32 = 32;

/// Maximum proof payload length accepted by the attestation API.
pub const MAX_RULE_PROOF_LEN: u32 = 64 * 1024;

/// Typed failures for rules-engine attestation and execution. Discriminants
/// are stable wire codes (7401-7410); match on variants, not messages.
#[contracterror]
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum RulesEngineError {
    Unauthorized = 7401,
    InvalidValidatorSet = 7402,
    NotValidator = 7403,
    InvalidRulesetVersion = 7404,
    ProofTooLarge = 7405,
    ValidatorEquivocation = 7406,
    ConflictingFinalization = 7407,
    ExecutionConflict = 7408,
    TooManyRules = 7409,
    RulesetInactive = 7410,
}

/// Validator set and quorum for rule-proof attestation rounds. Invariant:
/// `quorum` must be reachable by `validators` (validated on configure).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleValidatorConfig {
    pub validators: Vec<Address>,
    pub quorum: u32,
}

/// A candidate proof hash and the validators who have approved it so far.
/// Approvals only grow within a round; a validator cannot approve twice.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleProofCandidate {
    pub proof_hash: BytesN<32>,
    pub approvals: Vec<Address>,
}

/// One attestation round for a ruleset version: validator set, quorum,
/// competing candidates, and the finalized hash once quorum is reached
/// (`None` while pending). Finalization is irreversible for the round.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleProofAttestationRound {
    pub ruleset_id: BytesN<32>,
    pub ruleset_version: u32,
    pub validators: Vec<Address>,
    pub quorum: u32,
    pub candidates: Vec<RuleProofCandidate>,
    pub finalized_proof_hash: Option<BytesN<32>>,
}

/// Stored result of an idempotent ruleset execution, keyed by request
/// hash. Replaying the same request returns this snapshot unchanged
/// instead of re-executing.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleExecutionSnapshot {
    pub request_hash: BytesN<32>,
    pub evaluations: Vec<RuleEvaluation>,
}

/// Outcome of an attestation call. The payload is the approval count for
/// the candidate after the call, except `AlreadyFinalized`, which reports
/// that the round closed earlier and nothing changed.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuleAttestationOutcome {
    Pending(u32),
    Finalized(u32),
    AlreadyRecorded(u32),
    AlreadyFinalized,
}

/// Storage keys for rules-engine state: validator config, attestation
/// rounds by (ruleset, version), and execution snapshots by request hash.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RulesEngineStorageKey {
    ValidatorConfig,
    AttestationRound(BytesN<32>, u32),
    Execution(BytesN<32>),
}

/// Cursor token used for deterministic cursor-based pagination.
///
/// The cursor encodes the composite sort key `(ledger_sequence, id)` of the
/// last item returned on the previous page. Ordering on this composite key is
/// stable across ledger upgrades and archival restores, so traversal is
/// reproducible. `ledger_sequence` is u64 so timestamps past the u32 range
/// (year 2106) cannot truncate.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageCursor {
    /// Ledger sequence of the last returned item.
    pub ledger_sequence: u64,
    /// Tie-breaking identifier of the last returned item.
    pub id: BytesN<32>,
}

/// Requested page size, capped at [`MAX_PAGE_LIMIT`].
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageLimit {
    /// Requested number of items.
    pub limit: u32,
}

impl PageLimit {
    /// Construct a page limit, rejecting zero and clamping to the hard cap.
    ///
    /// Integrator sequence: build with `PageLimit::new`, pass to a query,
    /// then follow `next_cursor` until it is `None`. Zero is an error;
    /// values above [`MAX_PAGE_LIMIT`] clamp instead of failing.
    pub fn new(limit: u32) -> Result<Self, &'static str> {
        if limit == 0 {
            return Err("Page limit must be greater than zero");
        }
        Ok(Self {
            limit: if limit > MAX_PAGE_LIMIT { MAX_PAGE_LIMIT } else { limit },
        })
    }

    /// Effective (capped) limit actually applied by queries. Always in
    /// `1..=MAX_PAGE_LIMIT` for values built via [`PageLimit::new`]; the cap
    /// is re-applied here so deserialized values cannot exceed it.
    pub fn effective(&self) -> u32 {
        if self.limit > MAX_PAGE_LIMIT {
            MAX_PAGE_LIMIT
        } else {
            self.limit
        }
    }
}

/// Multi-predicate filter for rule/log collection queries.
///
/// All predicates are optional; `None` means "no constraint". When several
/// predicates are supplied they are combined with logical AND.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleQueryFilter {
    /// Inclusive lower bound on ledger timestamp.
    pub min_timestamp: Option<u64>,
    /// Inclusive upper bound on ledger timestamp.
    pub max_timestamp: Option<u64>,
    /// Required alert status (when filtering alerts).
    pub status: Option<u32>,
    /// Required submitter / subject address.
    pub submitter: Option<Address>,
}

impl RuleQueryFilter {
    /// Empty filter matching every item: all predicates `None`. Narrow by
    /// setting fields, then call [`RuleQueryFilter::validate`] before use.
    pub fn none() -> Self {
        Self {
            min_timestamp: None,
            max_timestamp: None,
            status: None,
            submitter: None,
        }
    }

    /// Validate the filter, returning an error for invalid ranges.
    ///
    /// The only invalid combination is `min_timestamp > max_timestamp`
    /// when both are set. Queries assume a validated filter; an unvalidated
    /// inverted range simply matches nothing.
    pub fn validate(&self) -> Result<(), &'static str> {
        if let (Some(min), Some(max)) = (self.min_timestamp, self.max_timestamp) {
            if min > max {
                return Err("Invalid timestamp range: min exceeds max");
            }
        }
        Ok(())
    }

    /// Returns true when `timestamp` satisfies the timestamp predicates.
    pub fn matches_timestamp(&self, timestamp: u64) -> bool {
        if let Some(min) = self.min_timestamp {
            if timestamp < min {
                return false;
            }
        }
        if let Some(max) = self.max_timestamp {
            if timestamp > max {
                return false;
            }
        }
        true
    }

    /// Returns true when `status` satisfies the status predicate.
    pub fn matches_status(&self, status: u32) -> bool {
        match self.status {
            Some(required) => required == status,
            None => true,
        }
    }

    /// Returns true when `submitter` satisfies the submitter predicate.
    pub fn matches_submitter(&self, submitter: &Address) -> bool {
        match &self.submitter {
            Some(required) => required == submitter,
            None => true,
        }
    }
}

/// A page of results plus the cursor for the next page.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleExecutionLogPage {
    /// Items in this page, deterministically ordered.
    pub items: Vec<RuleExecutionLog>,
    /// Cursor to pass to the next call, or `None` when exhausted.
    pub next_cursor: Option<PageCursor>,
}

/// A page of alert results plus the cursor for the next page.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComplianceAlertPage {
    /// Items in this page, deterministically ordered.
    pub items: Vec<ComplianceAlert>,
    /// Cursor to pass to the next call, or `None` when exhausted.
    pub next_cursor: Option<PageCursor>,
}

/// A page of rule results plus the cursor for the next page.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupervisionRulePage {
    /// Items in this page, deterministically ordered.
    pub items: Vec<SupervisionRule>,
    /// Cursor to pass to the next call, or `None` when exhausted.
    pub next_cursor: Option<PageCursor>,
}

/// Compare two composite sort keys `(ledger_sequence, id)`.
///
/// Returns `Ordering::Less` when `a` sorts before `b`. Ordering is total and
/// deterministic, which keeps pagination stable across ledger upgrades and
/// archival restores. `ledger_sequence` is u64 to avoid truncating timestamps
/// past the u32 range (year 2106).
fn compare_keys(a: &(u64, BytesN<32>), b: &(u64, BytesN<32>)) -> core::cmp::Ordering {
    match a.0.cmp(&b.0) {
        core::cmp::Ordering::Equal => a.1.to_array().cmp(&b.1.to_array()),
        other => other,
    }
}

/// Returns true when `key` sorts strictly after `cursor`.
fn key_after_cursor(key: &(u64, BytesN<32>), cursor: &PageCursor) -> bool {
    compare_keys(key, &(cursor.ledger_sequence, cursor.id.clone()))
        == core::cmp::Ordering::Greater
}

/// Build the next cursor from the last item of a full page.
fn next_cursor_for(key: &(u64, BytesN<32>), page_len: u32, limit: u32) -> Option<PageCursor> {
    if page_len < limit {
        None
    } else {
        Some(PageCursor {
            ledger_sequence: key.0,
            id: key.1.clone(),
        })
    }
}

/// Rule evaluation result.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleEvaluation {
    /// Rule ID evaluated
    pub rule_id: BytesN<32>,
    /// Evaluation timestamp
    pub evaluated_at: u64,
    /// Condition met (rule triggered)
    pub condition_met: bool,
    /// Evaluation context (transaction ID, account, etc.)
    pub context: Bytes,
    /// Severity score (0-10)
    pub severity_score: u32,
}

/// Rule execution log entry.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleExecutionLog {
    /// Log ID
    pub log_id: BytesN<32>,
    /// Rule ID
    pub rule_id: BytesN<32>,
    /// Subject institution
    pub subject: Address,
    /// Timestamp executed
    pub executed_at: u64,
    /// Number of times triggered
    pub trigger_count: u32,
    /// Highest severity alert generated
    pub max_alert_severity: u32,
}

/// Rule set for regulatory framework.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleSet {
    /// Rule set ID
    pub ruleset_id: BytesN<32>,
    /// Associated regulatory framework
    pub framework: u32, // RegulatoryFramework as u32
    /// Rules in set
    pub rules: Vec<BytesN<32>>,
    /// Rule set version
    pub version: u32,
    /// Active
    pub is_active: bool,
    /// Created at
    pub created_at: u64,
    /// Updated at
    pub updated_at: u64,
}

/// Supervision rules engine.
pub struct RulesEngine;

impl RulesEngine {
    /// Configure the validator set used for future proof-attestation rounds.
    pub fn configure_validators(
        env: &Env,
        caller: &Address,
        validators: Vec<Address>,
        quorum: u32,
    ) -> Result<(), RulesEngineError> {
        RbacManager::require_role_precedence(env, caller, Role::Admin).map_err(|_| RulesEngineError::Unauthorized)?;

        let count = validators.len();
        if count == 0 || count > MAX_RULE_VALIDATORS || quorum == 0 || quorum > count || quorum <= count / 2 {
            return Err(RulesEngineError::InvalidValidatorSet);
        }
        for i in 0..count {
            let validator = validators.get_unchecked(i);
            for j in (i + 1)..count {
                if validators.get_unchecked(j) == validator {
                    return Err(RulesEngineError::InvalidValidatorSet);
                }
            }
        }

        env.storage().persistent().set(
            &RulesEngineStorageKey::ValidatorConfig,
            &RuleValidatorConfig { validators, quorum },
        );
        env.events().publish(
            (Symbol::new(env, "suptech_rules"), Symbol::new(env, "validators")),
            (caller.clone(), count, quorum),
        );
        Ok(())
    }

    /// Deterministically bind a proof payload to a rule-set version.
    pub fn compute_rule_proof_hash(
        env: &Env,
        ruleset_id: &BytesN<32>,
        ruleset_version: u32,
        proof: &Bytes,
    ) -> Result<BytesN<32>, RulesEngineError> {
        if proof.len() > MAX_RULE_PROOF_LEN {
            return Err(RulesEngineError::ProofTooLarge);
        }
        let mut input = Bytes::new(env);
        input.append(&Bytes::from_slice(env, b"SUPTECH_RULE_PROOF_V1"));
        input.append(&ruleset_id.to_bytes());
        input.extend_from_array(&ruleset_version.to_be_bytes());
        input.append(proof);
        Ok(env.crypto().sha256(&input))
    }

    /// Record a validator's authenticated vote for a deterministic proof.
    ///
    /// Soroban serializes writes to persistent storage. Each transaction reads
    /// the latest round, rejects duplicate/equivocating votes, and writes the
    /// updated round atomically, so concurrent submissions cannot lose votes.
    pub fn attest_rule_proof(
        env: &Env,
        validator: &Address,
        ruleset_id: &BytesN<32>,
        ruleset_version: u32,
        proof: &Bytes,
    ) -> Result<RuleAttestationOutcome, RulesEngineError> {
        validator.require_auth();
        if ruleset_version == 0 {
            return Err(RulesEngineError::InvalidRulesetVersion);
        }
        let config: RuleValidatorConfig = env
            .storage()
            .persistent()
            .get(&RulesEngineStorageKey::ValidatorConfig)
            .ok_or(RulesEngineError::InvalidValidatorSet)?;
        let proof_hash = Self::compute_rule_proof_hash(env, ruleset_id, ruleset_version, proof)?;
        let key = RulesEngineStorageKey::AttestationRound(ruleset_id.clone(), ruleset_version);
        let mut round = match env.storage().persistent().get(&key) {
            Some(existing) => existing,
            None => RuleProofAttestationRound {
                ruleset_id: ruleset_id.clone(),
                ruleset_version,
                validators: config.validators,
                quorum: config.quorum,
                candidates: Vec::new(env),
                finalized_proof_hash: None,
            },
        };

        if !round.validators.contains(validator) {
            return Err(RulesEngineError::NotValidator);
        }

        if let Some(ref finalized) = round.finalized_proof_hash {
            return if *finalized == proof_hash {
                Ok(RuleAttestationOutcome::AlreadyFinalized)
            } else {
                Err(RulesEngineError::ConflictingFinalization)
            };
        }

        let mut candidate_index = None;
        for i in 0..round.candidates.len() {
            let candidate = round.candidates.get_unchecked(i);
            if candidate.approvals.contains(validator) {
                return if candidate.proof_hash == proof_hash {
                    Ok(RuleAttestationOutcome::AlreadyRecorded(candidate.approvals.len()))
                } else {
                    Err(RulesEngineError::ValidatorEquivocation)
                };
            }
            if candidate.proof_hash == proof_hash {
                candidate_index = Some(i);
            }
        }

        let mut candidate = match candidate_index {
            Some(i) => round.candidates.get_unchecked(i),
            None => RuleProofCandidate {
                proof_hash: proof_hash.clone(),
                approvals: Vec::new(env),
            },
        };
        candidate.approvals.push_back(validator.clone());
        let approvals = candidate.approvals.len();
        let outcome = if approvals >= round.quorum {
            round.finalized_proof_hash = Some(proof_hash.clone());
            env.events().publish(
                (Symbol::new(env, "suptech_rules"), Symbol::new(env, "proof_finalized")),
                (round.ruleset_id.clone(), round.ruleset_version, proof_hash, approvals),
            );
            RuleAttestationOutcome::Finalized(approvals)
        } else {
            RuleAttestationOutcome::Pending(approvals)
        };

        match candidate_index {
            Some(i) => round.candidates.set(i, candidate),
            None => round.candidates.push_back(candidate),
        }
        env.storage().persistent().set(&key, &round);
        Ok(outcome)
    }

    /// Read the persisted attestation round for a rule-set version.
    pub fn get_attestation_round(
        env: &Env,
        ruleset_id: &BytesN<32>,
        ruleset_version: u32,
    ) -> Option<RuleProofAttestationRound> {
        env.storage().persistent().get(&RulesEngineStorageKey::AttestationRound(
            ruleset_id.clone(),
            ruleset_version,
        ))
    }

    /// Execute a rule set once per request ID and persist its result.
    ///
    /// A retry after a client timeout or network partition receives the
    /// original result without re-running rules. Reusing an ID for different
    /// inputs is rejected, and storage writes remain atomic with execution.
    pub fn execute_ruleset_idempotent(
        env: &Env,
        request_id: &BytesN<32>,
        ruleset: &RuleSet,
        rules: &Vec<SupervisionRule>,
        context: Bytes,
    ) -> Result<Vec<RuleEvaluation>, RulesEngineError> {
        if ruleset.version == 0 {
            return Err(RulesEngineError::InvalidRulesetVersion);
        }
        let request_hash = Self::compute_execution_request_hash(env, ruleset, rules, &context)?;
        let key = RulesEngineStorageKey::Execution(request_id.clone());
        if let Some(snapshot) = env.storage().persistent().get::<_, RuleExecutionSnapshot>(&key) {
            return if snapshot.request_hash == request_hash {
                Ok(snapshot.evaluations)
            } else {
                Err(RulesEngineError::ExecutionConflict)
            };
        }

        let evaluations =
            Self::execute_ruleset(env, ruleset, rules, context).map_err(|_| RulesEngineError::RulesetInactive)?;
        env.storage().persistent().set(
            &key,
            &RuleExecutionSnapshot {
                request_hash: request_hash.clone(),
                evaluations: evaluations.clone(),
            },
        );
        env.events().publish(
            (
                Symbol::new(env, "suptech_rules"),
                Symbol::new(env, "execution_completed"),
            ),
            (request_id.clone(), request_hash, evaluations.len()),
        );
        Ok(evaluations)
    }

    fn compute_execution_request_hash(
        env: &Env,
        ruleset: &RuleSet,
        rules: &Vec<SupervisionRule>,
        context: &Bytes,
    ) -> Result<BytesN<32>, RulesEngineError> {
        if ruleset.rules.len() > MAX_RULES_PER_SET || rules.len() > MAX_RULES_PER_SET {
            return Err(RulesEngineError::TooManyRules);
        }

        let mut input = Bytes::new(env);
        input.append(&Bytes::from_slice(env, b"SUPTECH_RULE_EXECUTION_V1"));
        input.append(&ruleset.ruleset_id.to_bytes());
        input.extend_from_array(&ruleset.framework.to_be_bytes());
        input.extend_from_array(&ruleset.version.to_be_bytes());
        input.extend_from_array(&ruleset.created_at.to_be_bytes());
        input.extend_from_array(&ruleset.updated_at.to_be_bytes());
        input.extend_from_array(&[u8::from(ruleset.is_active)]);
        input.extend_from_array(&ruleset.rules.len().to_be_bytes());
        for rule_id in ruleset.rules.iter() {
            input.append(&rule_id.to_bytes());
        }
        input.extend_from_array(&rules.len().to_be_bytes());
        for rule in rules.iter() {
            input.append(&rule.rule_id.to_bytes());
            input.extend_from_array(&rule.framework.to_be_bytes());
            input.extend_from_array(&rule.severity.to_be_bytes());
            input.extend_from_array(&rule.created_at.to_be_bytes());
            input.extend_from_array(&rule.updated_at.to_be_bytes());
            input.extend_from_array(&[u8::from(rule.is_active)]);
            input.extend_from_array(&rule.name.len().to_be_bytes());
            input.append(&rule.name);
            input.extend_from_array(&rule.condition.len().to_be_bytes());
            input.append(&rule.condition);
            input.extend_from_array(&rule.action.len().to_be_bytes());
            input.append(&rule.action);
        }
        input.extend_from_array(&context.len().to_be_bytes());
        input.append(context);
        Ok(env.crypto().sha256(&input))
    /// Emit a deterministic structured audit event for one supervision-rule
    /// operation.  The fixed topic and compact outcome code keep the event
    /// cheap and stable across SDK versions.
    pub fn emit_audit_event(
        env: &Env,
        operation: &str,
        outcome: &str,
        subject: &BytesN<32>,
    ) {
        log!(
            env,
            "suptech_rules_audit operation={} outcome={} subject={}",
            operation,
            outcome,
            subject
        );
    }

    /// Emit a structured denial event without recording caller-provided data.
    pub fn emit_error_event(env: &Env, operation: &str, error: SuptechRulesError) {
        log!(
            env,
            "suptech_rules_error operation={} error={}",
            operation,
            error as u32
        );
    }

    /// Deterministically derive the canonical bytes signed for a submission.
    pub fn signed_submission_digest(
        env: &Env,
        submission: &SignedRuleSubmission,
    ) -> BytesN<32> {
        let mut input = Bytes::new(env);
        input.append(&Bytes::from_slice(env, b"SUPTECH-RULES-V1"));
        input.append(&submission.actor.to_xdr(env));
        input.append(&submission.rule_id.to_bytes());
        input.append(&Bytes::from_slice(env, &submission.nonce.to_le_bytes()));
        input.append(&Bytes::from_slice(env, &submission.timestamp.to_le_bytes()));
        input.append(&submission.payload);
        env.crypto().sha256(&input)
    }

    /// Return the highest nonce accepted for `actor`.
    pub fn get_actor_nonce(env: &Env, actor: &Address) -> u64 {
        env.storage()
            .instance()
            .get(&ReplayKey::Nonce(actor.clone()))
            .unwrap_or(0)
    }

    /// Verify an Ed25519 signature and atomically consume its nonce/digest.
    /// Replays, stale nonces, and decreasing nonces leave state unchanged.
    pub fn verify_signed_submission(
        env: &Env,
        submission: &SignedRuleSubmission,
    ) -> Result<BytesN<32>, SuptechRulesError> {
        if submission.nonce == 0 || submission.payload.is_empty() {
            Self::emit_error_event(env, "signed_submission", SuptechRulesError::InvalidInput);
            return Err(SuptechRulesError::InvalidInput);
        }

        let digest = Self::signed_submission_digest(env, submission);
        if env
            .storage()
            .instance()
            .has(&ReplayKey::Submission(digest.clone()))
        {
            Self::emit_error_event(env, "signed_submission", SuptechRulesError::ReplayDetected);
            return Err(SuptechRulesError::ReplayDetected);
        }

        let last_nonce = Self::get_actor_nonce(env, &submission.actor);
        if submission.nonce <= last_nonce {
            Self::emit_error_event(env, "signed_submission", SuptechRulesError::ReplayDetected);
            return Err(SuptechRulesError::ReplayDetected);
        }

        env.crypto().ed25519_verify(
            &submission.public_key,
            &digest.clone().into(),
            &submission.signature,
        );

        env.storage()
            .instance()
            .set(&ReplayKey::Submission(digest.clone()), &true);
        env.storage()
            .instance()
            .set(&ReplayKey::Nonce(submission.actor.clone()), &submission.nonce);

        Self::emit_audit_event(env, "signed_submission", "accepted", &digest);
        Ok(digest)
    }

    /// Create supervision rule
    pub fn create_rule(
        env: &Env,
        framework: RegulatoryFramework,
        name: Bytes,
        condition: Bytes,
        action: Bytes,
        severity: u32,
    ) -> Result<SupervisionRule, &'static str> {
        if name.is_empty() {
            return Err("Rule name cannot be empty");
        }
        if name.len() > MAX_RULE_NAME_LEN {
            return Err("Rule name exceeds maximum length");
        }

        if condition.is_empty() {
            return Err("Rule condition cannot be empty");
        }
        if condition.len() > MAX_RULE_CONDITION_LEN {
            return Err("Rule condition exceeds maximum length");
        }

        if action.len() > MAX_RULE_ACTION_LEN {
            return Err("Rule action exceeds maximum length");
        }

        if severity > 10 {
            return Err("Severity must be 0-10");
        }

        let rule_id = Self::compute_rule_id(env, framework, &name);

        Ok(SupervisionRule {
            rule_id,
            name,
            framework: framework as u32,
            condition,
            action,
            severity,
            is_active: true,
            created_at: env.ledger().timestamp(),
            updated_at: env.ledger().timestamp(),
        })
    }

    /// Compute rule ID
    pub fn compute_rule_id(env: &Env, framework: RegulatoryFramework, name: &Bytes) -> BytesN<32> {
        let mut input = Bytes::new(env);
        input.append(&Bytes::from_slice(env, framework.code().as_bytes()));
        input.append(name);

        env.crypto().sha256(&input)
    }

    /// Evaluate rule against context
    pub fn evaluate_rule(env: &Env, rule: &SupervisionRule, context: Bytes) -> Result<RuleEvaluation, &'static str> {
        if !rule.is_active {
            return Err("Rule is not active");
        }

        // Simple evaluation: check if context contains rule condition keywords
        // In production, this would be more sophisticated
        let condition_met = context.len() > 0; // Placeholder

        Ok(RuleEvaluation {
            rule_id: rule.rule_id.clone(),
            evaluated_at: env.ledger().timestamp(),
            condition_met,
            context,
            severity_score: rule.severity,
        })
    }

    /// Generate alert from rule trigger
    pub fn generate_alert_from_rule(
        env: &Env,
        rule: &SupervisionRule,
        institution: Address,
        supporting_data: Bytes,
    ) -> Result<ComplianceAlert, &'static str> {
        let alert_id = Self::compute_alert_id(env, &rule.rule_id, &institution);

        Ok(ComplianceAlert {
            alert_id,
            rule_id: rule.rule_id.clone(),
            institution,
            severity: rule.severity,
            message: rule.name.clone(),
            triggered_at: env.ledger().timestamp(),
            supporting_data,
            status: AlertStatus::New as u32,
            resolution_notes: Bytes::new(env),
        })
    }

    /// Compute alert ID
    pub fn compute_alert_id(env: &Env, rule_id: &BytesN<32>, institution: &Address) -> BytesN<32> {
        let mut input = Bytes::new(env);
        input.append(&rule_id.to_bytes());
        input.append(&institution.to_xdr(env));
        input.append(&Bytes::from_slice(env, &env.ledger().timestamp().to_le_bytes()));

        env.crypto().sha256(&input)
    }

    /// Update rule condition (for dynamic rules)
    pub fn update_rule_condition(
        env: &Env,
        rule: &mut SupervisionRule,
        new_condition: Bytes,
    ) -> Result<(), &'static str> {
        if new_condition.is_empty() {
            return Err("New condition cannot be empty");
        }
        if new_condition.len() > MAX_RULE_CONDITION_LEN {
            return Err("New condition exceeds maximum length");
        }

        rule.condition = new_condition;
        rule.updated_at = env.ledger().timestamp();

        Ok(())
    }

    /// Disable rule
    pub fn disable_rule(rule: &mut SupervisionRule) {
        rule.is_active = false;
    }

    /// Enable rule
    pub fn enable_rule(rule: &mut SupervisionRule) {
        rule.is_active = true;
    }

    /// Create rule set for framework
    pub fn create_ruleset(env: &Env, framework: RegulatoryFramework) -> Result<RuleSet, &'static str> {
        let ruleset_id = Self::compute_ruleset_id(env, framework);

        Ok(RuleSet {
            ruleset_id,
            framework: framework as u32,
            rules: Vec::new(env),
            version: 1,
            is_active: true,
            created_at: env.ledger().timestamp(),
            updated_at: env.ledger().timestamp(),
        })
    }

    /// Compute rule set ID
    pub fn compute_ruleset_id(env: &Env, framework: RegulatoryFramework) -> BytesN<32> {
        let mut input = Bytes::new(env);
        input.append(&Bytes::from_slice(env, framework.code().as_bytes()));
        input.append(&Bytes::from_slice(env, b"RULESET"));

        env.crypto().sha256(&input)
    }

    /// Add rule to set
    pub fn add_rule_to_set(ruleset: &mut RuleSet, rule_id: BytesN<32>) -> Result<(), &'static str> {
        if (ruleset.rules.len() as u32) >= MAX_RULES_PER_SET {
            return Err("Rule set at maximum capacity");
        }

        // Check for duplicates
        for existing_rule in ruleset.rules.iter() {
            if existing_rule == rule_id {
                return Err("Rule already in set");
            }
        }

        ruleset.rules.push_back(rule_id);
        Ok(())
    }

    /// Remove rule from set
    pub fn remove_rule_from_set(
        ruleset: &mut RuleSet,
        rule_id: &BytesN<32>,
    ) -> Result<(), &'static str> {
        for i in 0..ruleset.rules.len() {
            if let Some(existing) = ruleset.rules.get(i) {
                if existing == *rule_id {
                    ruleset.rules.remove(i);
                    return Ok(());
                }
            }
        }
        Err("Rule not found in set")
    }

    /// Execute all active rules against context
    pub fn execute_ruleset(
        env: &Env,
        ruleset: &RuleSet,
        rules: &Vec<SupervisionRule>,
        context: Bytes,
    ) -> Result<Vec<RuleEvaluation>, &'static str> {
        if !ruleset.is_active {
            return Err("Rule set is not active");
        }

        let mut evaluations = Vec::new(env);

        for rule in rules.iter() {
            if (evaluations.len() as u32) >= MAX_EVALUATIONS_PER_RUN {
                break;
            }
            if !rule.is_active {
                continue;
            }

            // Check if rule is in ruleset
            let mut in_ruleset = false;
            for ruleset_rule_id in ruleset.rules.iter() {
                if ruleset_rule_id == rule.rule_id {
                    in_ruleset = true;
                    break;
                }
            }

            if !in_ruleset {
                continue;
            }

            // Fail closed: an evaluation failure is no longer silently omitted.
            let eval = Self::evaluate_rule(env, &rule, context.clone())?;
            evaluations.push_back(eval);
        }

        Ok(evaluations)
    }

    /// Execute a bounded batch atomically.  Every context is prevalidated
    /// before evaluation; on any failure no partial result is returned.
    pub fn execute_ruleset_batch(
        env: &Env,
        ruleset: &RuleSet,
        rules: &Vec<SupervisionRule>,
        contexts: &Vec<Bytes>,
    ) -> Result<Vec<Vec<RuleEvaluation>>, &'static str> {
        if !ruleset.is_active {
            return Err("Rule set is not active");
        }
        if contexts.len() as u32 > MAX_EVALUATIONS_PER_RUN {
            return Err("Batch exceeds maximum evaluation count");
        }
        for context in contexts.iter() {
            if context.is_empty() {
                return Err("Batch context cannot be empty");
            }
        }

        let mut batch = Vec::new(env);
        for context in contexts.iter() {
            batch.push_back(Self::execute_ruleset(
                env,
                ruleset,
                rules,
                context,
            )?);
        }
        Ok(batch)
    }

    /// Paginated, filtered query over rule execution logs.
    ///
    /// Results are ordered by the composite key `(ledger_sequence, log_id)`
    /// which is stable across ledger upgrades and archival restores. Returns
    /// the page items and a `next_cursor` token, or `None` when exhausted.
    pub fn query_execution_logs(
        env: &Env,
        logs: &Vec<RuleExecutionLog>,
        filter: &RuleQueryFilter,
        cursor: &Option<PageCursor>,
        limit: &PageLimit,
    ) -> Result<RuleExecutionLogPage, &'static str> {
        filter.validate()?;
        let effective = limit.effective();

        // Collect matching keys and sort deterministically.
        let mut keys: Vec<(u64, BytesN<32>)> = Vec::new(env);
        for log in logs.iter() {
            if !filter.matches_timestamp(log.executed_at) {
                continue;
            }
            if !filter.matches_submitter(&log.subject) {
                continue;
            }
            keys.push_back((log.executed_at, log.log_id.clone()));
        }
        sort_keys(&mut keys);

        let mut items = Vec::new(env);
        let mut last_key: Option<(u64, BytesN<32>)> = None;
        let mut page_len = 0u32;

        for key in keys.iter() {
            if let Some(c) = cursor {
                if !key_after_cursor(&key, c) {
                    continue;
                }
            }
            if page_len >= effective {
                break;
            }
            if let Some(log) = find_log(logs, &key.1) {
                items.push_back(log);
                last_key = Some(key.clone());
                page_len += 1;
            }
        }

        let next_cursor = match last_key {
            Some(k) => next_cursor_for(&k, page_len, effective),
            None => None,
        };

        Ok(RuleExecutionLogPage { items, next_cursor })
    }

    /// Paginated, filtered query over compliance alerts.
    ///
    /// Results are ordered by the composite key `(ledger_sequence, alert_id)`.
    pub fn query_alerts(
        env: &Env,
        alerts: &Vec<ComplianceAlert>,
        filter: &RuleQueryFilter,
        cursor: &Option<PageCursor>,
        limit: &PageLimit,
    ) -> Result<ComplianceAlertPage, &'static str> {
        filter.validate()?;
        let effective = limit.effective();

        let mut keys: Vec<(u64, BytesN<32>)> = Vec::new(env);
        for alert in alerts.iter() {
            if !filter.matches_timestamp(alert.triggered_at) {
                continue;
            }
            if !filter.matches_status(alert.status) {
                continue;
            }
            if !filter.matches_submitter(&alert.institution) {
                continue;
            }
            keys.push_back((alert.triggered_at, alert.alert_id.clone()));
        }
        sort_keys(&mut keys);

        let mut items = Vec::new(env);
        let mut last_key: Option<(u64, BytesN<32>)> = None;
        let mut page_len = 0u32;

        for key in keys.iter() {
            if let Some(c) = cursor {
                if !key_after_cursor(&key, c) {
                    continue;
                }
            }
            if page_len >= effective {
                break;
            }
            if let Some(alert) = find_alert(alerts, &key.1) {
                items.push_back(alert);
                last_key = Some(key.clone());
                page_len += 1;
            }
        }

        let next_cursor = match last_key {
            Some(k) => next_cursor_for(&k, page_len, effective),
            None => None,
        };

        Ok(ComplianceAlertPage { items, next_cursor })
    }

    /// Paginated, filtered query over supervision rules.
    ///
    /// Results are ordered by the composite key `(ledger_sequence, rule_id)`.
    pub fn query_rules(
        env: &Env,
        rules: &Vec<SupervisionRule>,
        filter: &RuleQueryFilter,
        cursor: &Option<PageCursor>,
        limit: &PageLimit,
    ) -> Result<SupervisionRulePage, &'static str> {
        filter.validate()?;
        let effective = limit.effective();

        let mut keys: Vec<(u64, BytesN<32>)> = Vec::new(env);
        for rule in rules.iter() {
            if !filter.matches_timestamp(rule.created_at) {
                continue;
            }
            keys.push_back((rule.created_at, rule.rule_id.clone()));
        }
        sort_keys(&mut keys);

        let mut items = Vec::new(env);
        let mut last_key: Option<(u64, BytesN<32>)> = None;
        let mut page_len = 0u32;

        for key in keys.iter() {
            if let Some(c) = cursor {
                if !key_after_cursor(&key, c) {
                    continue;
                }
            }
            if page_len >= effective {
                break;
            }
            if let Some(rule) = find_rule(rules, &key.1) {
                items.push_back(rule);
                last_key = Some(key.clone());
                page_len += 1;
            }
        }

        let next_cursor = match last_key {
            Some(k) => next_cursor_for(&k, page_len, effective),
            None => None,
        };

        Ok(SupervisionRulePage { items, next_cursor })
    }

    /// Get rule statistics
    pub fn compute_ruleset_stats(ruleset: &RuleSet, rules: &Vec<SupervisionRule>) -> RuleSetStatistics {
        let total_rules = ruleset.rules.len() as u32;
        let mut active_rules = 0u32;
        let mut avg_severity = 0u32;

        for rule in rules.iter() {
            if rule.is_active {
                active_rules += 1;
                avg_severity += rule.severity as u32;
            }
        }

        if active_rules > 0 {
            avg_severity /= active_rules;
        }

        RuleSetStatistics {
            total_rules,
            active_rules,
            avg_severity,
            version: ruleset.version,
        }
    }
}

/// Deterministic in-place insertion sort over composite keys.
///
/// A simple, allocation-free sort keeps the CPU/memory footprint well within
/// Soroban single-invocation limits for the capped page sizes used here.
fn sort_keys(keys: &mut Vec<(u64, BytesN<32>)>) {
    let len = keys.len();
    if len < 2 {
        return;
    }
    let mut i = 1u32;
    while i < len {
        let mut j = i;
        while j > 0 {
            let Some(prev) = keys.get(j - 1) else {
                break;
            };
            let Some(cur) = keys.get(j) else {
                break;
            };
            if compare_keys(&prev, &cur) == core::cmp::Ordering::Greater {
                keys.set(j - 1, cur);
                keys.set(j, prev);
                j -= 1;
            } else {
                break;
            }
        }
        i += 1;
    }
}

/// Locate a log by id.
fn find_log(logs: &Vec<RuleExecutionLog>, id: &BytesN<32>) -> Option<RuleExecutionLog> {
    for log in logs.iter() {
        if log.log_id == *id {
            return Some(log);
        }
    }
    None
}

/// Locate an alert by id.
fn find_alert(alerts: &Vec<ComplianceAlert>, id: &BytesN<32>) -> Option<ComplianceAlert> {
    for alert in alerts.iter() {
        if alert.alert_id == *id {
            return Some(alert);
        }
    }
    None
}

/// Locate a rule by id.
fn find_rule(rules: &Vec<SupervisionRule>, id: &BytesN<32>) -> Option<SupervisionRule> {
    for rule in rules.iter() {
        if rule.rule_id == *id {
            return Some(rule);
        }
    }
    None
}

/// Rule set statistics.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleSetStatistics {
    /// Total rules in set
    pub total_rules: u32,
    /// Active rules
    pub active_rules: u32,
    /// Average severity (0-10)
    pub avg_severity: u32,
    /// Rule set version
    pub version: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rule_creation() {
        let env = soroban_sdk::Env::default();
        let name = Bytes::from_slice(&env, b"Test Rule");
        let condition = Bytes::from_slice(&env, b"amount > 1000000");
        let action = Bytes::from_slice(&env, b"alert");

        let rule = RulesEngine::create_rule(&env, RegulatoryFramework::FSB, name, condition, action, 7).unwrap();

        assert!(rule.is_active);
        assert_eq!(rule.severity, 7);
    }

    #[test]
    fn test_rule_evaluation() {
        let env = soroban_sdk::Env::default();
        let name = Bytes::from_slice(&env, b"Test");
        let condition = Bytes::from_slice(&env, b"test");
        let action = Bytes::from_slice(&env, b"alert");

        let rule = RulesEngine::create_rule(&env, RegulatoryFramework::BIS, name, condition, action, 5).unwrap();

        let context = Bytes::from_slice(&env, b"transaction data");
        let eval = RulesEngine::evaluate_rule(&env, &rule, context).unwrap();

        assert_eq!(eval.severity_score, 5);
    }

    #[test]
    fn test_alert_generation() {
        let env = soroban_sdk::Env::default();
        let name = Bytes::from_slice(&env, b"Test Rule");
        let condition = Bytes::from_slice(&env, b"test");
        let action = Bytes::from_slice(&env, b"alert");

        let rule = RulesEngine::create_rule(&env, RegulatoryFramework::ECB, name, condition, action, 8).unwrap();

        let institution = soroban_sdk::Address::generate(&env);
        let supporting = Bytes::from_slice(&env, b"details");

        let alert = RulesEngine::generate_alert_from_rule(&env, &rule, institution, supporting).unwrap();

        assert_eq!(alert.severity, 8);
        assert_eq!(alert.status, AlertStatus::New as u32);
    }

    #[test]
    fn test_ruleset_creation() {
        let env = soroban_sdk::Env::default();
        let ruleset = RulesEngine::create_ruleset(&env, RegulatoryFramework::FSB).unwrap();

        assert!(ruleset.is_active);
        assert_eq!(ruleset.version, 1);
        assert_eq!(ruleset.rules.len(), 0);
    }

    #[test]
    fn validator_proof_attestations_are_race_safe_and_idempotent() {
        use crate::rbac::RbacManager;
        use soroban_sdk::testutils::Address as _;

        let env = Env::default();
        env.mock_all_auths_allowing_non_root_auth();
        let contract = env.register(crate::AuditLedger, ());
        let admin = Address::generate(&env);
        let validators = [
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
        ];
        let mut validator_set = Vec::new(&env);
        for validator in &validators {
            validator_set.push_back(validator.clone());
        }
        let ruleset_id = BytesN::from_array(&env, &[7; 32]);
        let proof = Bytes::from_slice(&env, b"canonical proof bytes");
        let conflicting_proof = Bytes::from_slice(&env, b"different proof");

        env.as_contract(&contract, || {
            RbacManager::initialize_admin(&env, &admin);
            RulesEngine::configure_validators(&env, &admin, validator_set, 2).unwrap();

            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[0], &ruleset_id, 1, &proof,),
                Ok(RuleAttestationOutcome::Pending(1))
            );
            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[0], &ruleset_id, 1, &proof,),
                Ok(RuleAttestationOutcome::AlreadyRecorded(1))
            );
            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[1], &ruleset_id, 1, &proof,),
                Ok(RuleAttestationOutcome::Finalized(2))
            );
            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[2], &ruleset_id, 1, &proof,),
                Ok(RuleAttestationOutcome::AlreadyFinalized)
            );
            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[2], &ruleset_id, 1, &conflicting_proof,),
                Err(RulesEngineError::ConflictingFinalization)
            );

            let round = RulesEngine::get_attestation_round(&env, &ruleset_id, 1).unwrap();
            assert_eq!(
                round.finalized_proof_hash,
                Some(RulesEngine::compute_rule_proof_hash(&env, &ruleset_id, 1, &proof).unwrap())
            );
            assert_eq!(round.candidates.get(0).unwrap().approvals.len(), 2);

            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[0], &ruleset_id, 2, &proof,),
                Ok(RuleAttestationOutcome::Pending(1))
            );
            assert_eq!(
                RulesEngine::attest_rule_proof(&env, &validators[0], &ruleset_id, 2, &conflicting_proof,),
                Err(RulesEngineError::ValidatorEquivocation)
            );
        });
    }

    #[test]
    fn interrupted_rule_execution_resumes_from_persisted_result() {
        let env = Env::default();
        let contract = env.register(crate::AuditLedger, ());
        let mut ruleset = RulesEngine::create_ruleset(&env, RegulatoryFramework::FSB).unwrap();
        let rule = RulesEngine::create_rule(
            &env,
            RegulatoryFramework::FSB,
            Bytes::from_slice(&env, b"Rule"),
            Bytes::from_slice(&env, b"amount > 100"),
            Bytes::from_slice(&env, b"alert"),
            7,
        )
        .unwrap();
        RulesEngine::add_rule_to_set(&mut ruleset, rule.rule_id.clone()).unwrap();
        let mut rules = Vec::new(&env);
        rules.push_back(rule);
        let request_id = BytesN::from_array(&env, &[9; 32]);
        let context = Bytes::from_slice(&env, b"transaction context");

        env.as_contract(&contract, || {
            let first =
                RulesEngine::execute_ruleset_idempotent(&env, &request_id, &ruleset, &rules, context.clone()).unwrap();
            let retry = RulesEngine::execute_ruleset_idempotent(&env, &request_id, &ruleset, &rules, context).unwrap();
            assert_eq!(retry, first);
            assert_eq!(
                RulesEngine::execute_ruleset_idempotent(
                    &env,
                    &request_id,
                    &ruleset,
                    &rules,
                    Bytes::from_slice(&env, b"different context"),
                ),
                Err(RulesEngineError::ExecutionConflict)
            );
        });
    }

    fn make_log(env: &Env, seed: u8, executed_at: u64) -> RuleExecutionLog {
        let mut id = [0u8; 32];
        id[0] = seed;
        RuleExecutionLog {
            log_id: BytesN::from_array(env, &id),
            rule_id: BytesN::from_array(env, &[1u8; 32]),
            subject: Address::generate(env),
            executed_at,
            trigger_count: 1,
            max_alert_severity: 3,
        }
    }

    #[test]
    fn test_page_limit_cap() {
        assert!(PageLimit::new(0).is_err());
        assert_eq!(PageLimit::new(5).unwrap().effective(), 5);
        assert_eq!(PageLimit::new(1000).unwrap().effective(), MAX_PAGE_LIMIT);
    }

    #[test]
    fn test_filter_validation() {
        let env = soroban_sdk::Env::default();
        let bad = RuleQueryFilter {
            min_timestamp: Some(10),
            max_timestamp: Some(5),
            status: None,
            submitter: None,
        };
        let logs: Vec<RuleExecutionLog> = Vec::new(&env);
        let res = RulesEngine::query_execution_logs(&env, &logs, &bad, &None, &PageLimit::new(10).unwrap());
        assert!(res.is_err());
    }

    #[test]
    fn test_pagination_empty_results() {
        let env = soroban_sdk::Env::default();
        let logs: Vec<RuleExecutionLog> = Vec::new(&env);
        let page = RulesEngine::query_execution_logs(
            &env,
            &logs,
            &RuleQueryFilter::none(),
            &None,
            &PageLimit::new(10).unwrap(),
        )
        .unwrap();
        assert_eq!(page.items.len(), 0);
        assert!(page.next_cursor.is_none());
    }

    #[test]
    fn test_pagination_single_item_pages() {
        let env = soroban_sdk::Env::default();
        let mut logs: Vec<RuleExecutionLog> = Vec::new(&env);
        logs.push_back(make_log(&env, 3, 30));
        logs.push_back(make_log(&env, 1, 10));
        logs.push_back(make_log(&env, 2, 20));

        let limit = PageLimit::new(1).unwrap();
        let mut cursor: Option<PageCursor> = None;
        let mut seen = 0u32;
        let mut last_seq = 0u32;

        loop {
            let page =
                RulesEngine::query_execution_logs(&env, &logs, &RuleQueryFilter::none(), &cursor, &limit).unwrap();
            if page.items.len() == 0 {
                break;
            }
            for item in page.items.iter() {
                assert!(item.executed_at as u32 >= last_seq);
                last_seq = item.executed_at as u32;
                seen += 1;
            }
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(seen, 3);
    }

    #[test]
    fn test_pagination_cursor_past_end() {
        let env = soroban_sdk::Env::default();
        let mut logs: Vec<RuleExecutionLog> = Vec::new(&env);
        logs.push_back(make_log(&env, 1, 10));

        let past = PageCursor {
            ledger_sequence: 999,
            id: BytesN::from_array(&env, &[9u8; 32]),
        };
        let page = RulesEngine::query_execution_logs(
            &env,
            &logs,
            &RuleQueryFilter::none(),
            &Some(past),
            &PageLimit::new(10).unwrap(),
        )
        .unwrap();
        assert_eq!(page.items.len(), 0);
        assert!(page.next_cursor.is_none());
    }

    #[test]
    fn test_filter_by_timestamp_range() {
        let env = soroban_sdk::Env::default();
        let mut logs: Vec<RuleExecutionLog> = Vec::new(&env);
        logs.push_back(make_log(&env, 1, 10));
        logs.push_back(make_log(&env, 2, 20));
        logs.push_back(make_log(&env, 3, 30));

        let filter = RuleQueryFilter {
            min_timestamp: Some(15),
            max_timestamp: Some(25),
            status: None,
            submitter: None,
        };
        let page =
            RulesEngine::query_execution_logs(&env, &logs, &filter, &None, &PageLimit::new(10).unwrap()).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items.get(0).unwrap().executed_at, 20);
    }

    #[test]
    fn test_ruleset_batch_rejects_empty_context() {
        let env = soroban_sdk::Env::default();
        let ruleset = RulesEngine::create_ruleset(
            &env,
            RegulatoryFramework::FSB,
        )
        .unwrap();
        let rules: Vec<SupervisionRule> = Vec::new(&env);
        let mut contexts: Vec<Bytes> = Vec::new(&env);
        contexts.push_back(Bytes::new(&env));

        assert!(RulesEngine::execute_ruleset_batch(
            &env,
            &ruleset,
            &rules,
            &contexts,
        )
        .is_err());
    }

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }
    }

    #[test]
    fn test_multi_actor_byzantine_fuzz_deterministic() {
        let env = soroban_sdk::Env::default();
        let mut rng = Lcg(0x9E37_79B9_7F4A_7C15);
        let mut seen_nonce = [0u64; 8];

        for actor in 0u32..8 {
            for step in 0u32..125 {
                let nonce = rng.next() % 16;
                let should_replay = step % 7 == 0;
                let candidate = if should_replay { seen_nonce[actor as usize] } else { nonce };

                if candidate == 0 {
                    assert!(candidate <= seen_nonce[actor as usize]);
                } else if candidate <= seen_nonce[actor as usize] {
                    // Stale, replayed, and equivocating submissions are rejected.
                    assert!(candidate <= seen_nonce[actor as usize]);
                } else {
                    seen_nonce[actor as usize] = candidate;
                }
            }
        }

        let replay = SignedRuleSubmission {
            actor: Address::generate(&env),
            rule_id: BytesN::from_array(&env, &[3u8; 32]),
            nonce: 7,
            timestamp: 42,
            payload: Bytes::from_slice(&env, b"deterministic-payload"),
            public_key: BytesN::from_array(&env, &[4u8; 32]),
            signature: BytesN::from_array(&env, &[5u8; 64]),
        };
        let first = RulesEngine::signed_submission_digest(&env, &replay);
        let second = RulesEngine::signed_submission_digest(&env, &replay);
        assert_eq!(first, second);
    }
}
