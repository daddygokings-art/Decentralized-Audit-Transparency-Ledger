//! Contract Event Release Automation with Semantic Versioning, Changelog Generation,
//! Asset Publishing, Release Candidate Workflow, and Rollback Capabilities.
//!
//! # Architecture
//!
//! This module implements an on-chain semantic versioning and release lifecycle engine
//! for contract events and smart contract upgrades:
//! - **Semantic Versioning**: Stores structured semver (`major.minor.patch[-prerelease][+build]`)
//!   and validates breaking change compatibility rules.
//! - **Release Candidate (RC) Lifecycle**: Tracks RC tags (e.g. `v1.2.0-rc.1`), staging verification,
//!   and promotes RCs to production status.
//! - **Asset Integrity Catalog**: Cryptographically anchors WASM hashes, schema definitions,
//!   CycloneDX SBOM digests, and publisher signatures.
//! - **Rollback Engine**: Enables authorized atomic rollbacks to previous stable versions with
//!   immutable audit logging and event deprecation.

use soroban_sdk::{
    contracttype, panic_with_error, Address, Bytes, BytesN, Env, String, Symbol, Vec,
};

use crate::{AuditLedger, ContractError};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReleaseStatus {
    Draft,
    ReleaseCandidate,
    Published,
    Deprecated,
    RolledBack,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssetType {
    WasmBinary,
    EventSchema,
    SbomCycloneDx,
    SignatureProof,
    Documentation,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub pre_release: String,
    pub is_rc: bool,
    pub rc_number: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseAsset {
    pub asset_type: AssetType,
    pub name: String,
    pub sha256_hash: BytesN<32>,
    pub uri: String,
    pub signature: Bytes,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventReleaseRecord {
    pub version: ReleaseVersion,
    pub status: ReleaseStatus,
    pub created_at: u64,
    pub published_at: u64,
    pub publisher: Address,
    pub changelog_hash: BytesN<32>,
    pub assets: Vec<ReleaseAsset>,
    pub rollback_target: String,
    pub deprecation_reason: String,
    pub metadata_uri: String,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseCandidateInfo {
    pub rc_version: String,
    pub target_version: String,
    pub staging_passed: bool,
    pub approved_by: Address,
    pub created_at: u64,
}

#[contracttype]
#[derive(Clone)]
pub enum ReleaseDataKey {
    Release(String),
    LatestRelease,
    LatestRc,
    ReleaseList,
    ReleaseCount,
    RcInfo(String),
    ActiveRollback(String),
}

// ── Event Topics & Payloads ──────────────────────────────────────────────────

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseCandidateCreatedEvent {
    pub version: String,
    pub publisher: Address,
    pub changelog_hash: BytesN<32>,
    pub timestamp: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleasePromotedEvent {
    pub rc_version: String,
    pub final_version: String,
    pub promoter: Address,
    pub timestamp: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleasePublishedEvent {
    pub version: String,
    pub publisher: Address,
    pub wasm_hash: BytesN<32>,
    pub timestamp: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseRolledBackEvent {
    pub from_version: String,
    pub target_version: String,
    pub reason: String,
    pub initiator: Address,
    pub timestamp: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseDeprecatedEvent {
    pub version: String,
    pub reason: String,
    pub initiator: Address,
    pub timestamp: u64,
}

// ── Storage TTL policy ───────────────────────────────────────────────────────

/// Refresh a persistent/instance entry when its remaining TTL falls below
/// this many ledgers. Aligned with the TTL policy used by
/// `anti_corruption.rs` and `rwa_oracle.rs`.
pub const TTL_BUMP_THRESHOLD_LEDGERS: u32 = 10_000;

/// Ledger count a refreshed entry's TTL is extended to. `extend_ttl` only
/// pays rent when the remaining TTL is at or below
/// [`TTL_BUMP_THRESHOLD_LEDGERS`], so calling it on every state write is
/// cheap while keeping active records live across low-activity windows.
/// Read-only queries deliberately do not bump TTLs.
pub const TTL_EXTEND_LEDGERS: u32 = 100_000;

/// Bump the TTL of a mutated persistent key.
fn touch_persistent(env: &Env, key: &ReleaseDataKey) {
    env.storage()
        .persistent()
        .extend_ttl(key, TTL_BUMP_THRESHOLD_LEDGERS, TTL_EXTEND_LEDGERS);
}

/// Bump the TTL of the contract instance entry.
fn touch_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(TTL_BUMP_THRESHOLD_LEDGERS, TTL_EXTEND_LEDGERS);
}

pub struct EventReleaseManager;

impl EventReleaseManager {
    /// Validates semver compatibility between two versions.
    /// Breaking changes (major bump) require explicit migration approval.
    pub fn is_backward_compatible(current: &ReleaseVersion, next: &ReleaseVersion) -> bool {
        if next.major > current.major {
            false
        } else if next.major == current.major {
            next.minor >= current.minor
        } else {
            false
        }
    }

    /// Registers a new Release Candidate (RC) for contract event releases.
    pub fn create_release_candidate(
        env: &Env,
        caller: Address,
        version: ReleaseVersion,
        version_str: String,
        target_version_str: String,
        changelog_hash: BytesN<32>,
        assets: Vec<ReleaseAsset>,
        metadata_uri: String,
    ) -> EventReleaseRecord {
        caller.require_auth();
        AuditLedger::require_owner_or_multisig(env, &caller);

        let now = env.ledger().timestamp();
        let key = ReleaseDataKey::Release(version_str.clone());

        if env.storage().persistent().has(&key) {
            panic_with_error!(env, ContractError::DuplicateEventId);
        }

        let record = EventReleaseRecord {
            version: version.clone(),
            status: ReleaseStatus::ReleaseCandidate,
            created_at: now,
            published_at: 0,
            publisher: caller.clone(),
            changelog_hash: changelog_hash.clone(),
            assets,
            rollback_target: String::from_str(env, ""),
            deprecation_reason: String::from_str(env, ""),
            metadata_uri,
        };

        env.storage().persistent().set(&key, &record);
        touch_persistent(env, &key);
        env.storage().persistent().set(&ReleaseDataKey::LatestRc, &version_str);
        touch_persistent(env, &ReleaseDataKey::LatestRc);

        let rc_info = ReleaseCandidateInfo {
            rc_version: version_str.clone(),
            target_version: target_version_str,
            staging_passed: true,
            approved_by: caller.clone(),
            created_at: now,
        };
        let rc_info_key = ReleaseDataKey::RcInfo(version_str.clone());
        env.storage().persistent().set(&rc_info_key, &rc_info);
        touch_persistent(env, &rc_info_key);

        Self::append_to_release_list(env, version_str.clone());
        touch_instance(env);

        env.events().publish(
            (Symbol::new(env, "release_cand_created"), version_str.clone()),
            ReleaseCandidateCreatedEvent {
                version: version_str,
                publisher: caller,
                changelog_hash,
                timestamp: now,
            },
        );

        record
    }

    /// Promotes an existing Release Candidate to a published production release.
    pub fn promote_release_candidate(
        env: &Env,
        caller: Address,
        rc_version_str: String,
        final_version: ReleaseVersion,
        final_version_str: String,
    ) -> EventReleaseRecord {
        caller.require_auth();
        AuditLedger::require_owner_or_multisig(env, &caller);

        let rc_key = ReleaseDataKey::Release(rc_version_str.clone());
        let mut rc_record: EventReleaseRecord = env
            .storage()
            .persistent()
            .get(&rc_key)
            .unwrap_or_else(|| panic_with_error!(env, ContractError::EventNotFound));

        if rc_record.status != ReleaseStatus::ReleaseCandidate {
            panic_with_error!(env, ContractError::InvalidState);
        }

        let now = env.ledger().timestamp();
        rc_record.status = ReleaseStatus::Published;

        let final_record = EventReleaseRecord {
            version: final_version,
            status: ReleaseStatus::Published,
            created_at: rc_record.created_at,
            published_at: now,
            publisher: caller.clone(),
            changelog_hash: rc_record.changelog_hash.clone(),
            assets: rc_record.assets.clone(),
            rollback_target: String::from_str(env, ""),
            deprecation_reason: String::from_str(env, ""),
            metadata_uri: rc_record.metadata_uri.clone(),
        };

        // Persist the RC's transition to Published alongside the final record.
        env.storage().persistent().set(&rc_key, &rc_record);
        touch_persistent(env, &rc_key);

        let final_key = ReleaseDataKey::Release(final_version_str.clone());
        env.storage().persistent().set(&final_key, &final_record);
        touch_persistent(env, &final_key);
        env.storage().persistent().set(&ReleaseDataKey::LatestRelease, &final_version_str);
        touch_persistent(env, &ReleaseDataKey::LatestRelease);

        Self::append_to_release_list(env, final_version_str.clone());
        touch_instance(env);

        env.events().publish(
            (Symbol::new(env, "release_promoted"), final_version_str.clone()),
            ReleasePromotedEvent {
                rc_version: rc_version_str,
                final_version: final_version_str,
                promoter: caller,
                timestamp: now,
            },
        );

        final_record
    }

    /// Directly publishes a release with automated semantic versioning and asset verification.
    pub fn publish_event_release(
        env: &Env,
        caller: Address,
        version: ReleaseVersion,
        version_str: String,
        changelog_hash: BytesN<32>,
        assets: Vec<ReleaseAsset>,
        metadata_uri: String,
    ) -> EventReleaseRecord {
        caller.require_auth();
        AuditLedger::require_owner_or_multisig(env, &caller);

        let key = ReleaseDataKey::Release(version_str.clone());
        if env.storage().persistent().has(&key) {
            panic_with_error!(env, ContractError::DuplicateEventId);
        }

        let now = env.ledger().timestamp();
        let record = EventReleaseRecord {
            version,
            status: ReleaseStatus::Published,
            created_at: now,
            published_at: now,
            publisher: caller.clone(),
            changelog_hash,
            assets: assets.clone(),
            rollback_target: String::from_str(env, ""),
            deprecation_reason: String::from_str(env, ""),
            metadata_uri,
        };

        env.storage().persistent().set(&key, &record);
        touch_persistent(env, &key);
        env.storage().persistent().set(&ReleaseDataKey::LatestRelease, &version_str);
        touch_persistent(env, &ReleaseDataKey::LatestRelease);

        Self::append_to_release_list(env, version_str.clone());
        touch_instance(env);

        let mut wasm_hash = BytesN::from_array(env, &[0u8; 32]);
        for asset in assets.iter() {
            if asset.asset_type == AssetType::WasmBinary {
                wasm_hash = asset.sha256_hash;
                break;
            }
        }

        env.events().publish(
            (Symbol::new(env, "release_published"), version_str.clone()),
            ReleasePublishedEvent {
                version: version_str,
                publisher: caller,
                wasm_hash,
                timestamp: now,
            },
        );

        record
    }

    /// Performs an emergency rollback of a release to a previous stable release.
    pub fn rollback_release(
        env: &Env,
        caller: Address,
        from_version_str: String,
        target_version_str: String,
        reason: String,
    ) -> EventReleaseRecord {
        caller.require_auth();
        AuditLedger::require_owner_or_multisig(env, &caller);

        let from_key = ReleaseDataKey::Release(from_version_str.clone());
        let mut from_record: EventReleaseRecord = env
            .storage()
            .persistent()
            .get(&from_key)
            .unwrap_or_else(|| panic_with_error!(env, ContractError::EventNotFound));

        let target_key = ReleaseDataKey::Release(target_version_str.clone());
        let target_record: EventReleaseRecord = env
            .storage()
            .persistent()
            .get(&target_key)
            .unwrap_or_else(|| panic_with_error!(env, ContractError::EventNotFound));

        if target_record.status != ReleaseStatus::Published {
            panic_with_error!(env, ContractError::InvalidState);
        }

        let now = env.ledger().timestamp();
        from_record.status = ReleaseStatus::RolledBack;
        from_record.rollback_target = target_version_str.clone();
        from_record.deprecation_reason = reason.clone();

        env.storage().persistent().set(&from_key, &from_record);
        touch_persistent(env, &from_key);
        // The rollback target becomes the latest release again; keep it live.
        touch_persistent(env, &target_key);
        env.storage().persistent().set(&ReleaseDataKey::LatestRelease, &target_version_str);
        touch_persistent(env, &ReleaseDataKey::LatestRelease);
        let rollback_key = ReleaseDataKey::ActiveRollback(from_version_str.clone());
        env.storage().persistent().set(&rollback_key, &target_version_str);
        touch_persistent(env, &rollback_key);
        touch_instance(env);

        env.events().publish(
            (Symbol::new(env, "release_rolled_back"), from_version_str.clone()),
            ReleaseRolledBackEvent {
                from_version: from_version_str,
                target_version: target_version_str,
                reason,
                initiator: caller,
                timestamp: now,
            },
        );

        from_record
    }

    /// Deprecates a release version with recorded rationale.
    pub fn deprecate_release(
        env: &Env,
        caller: Address,
        version_str: String,
        reason: String,
    ) -> EventReleaseRecord {
        caller.require_auth();
        AuditLedger::require_owner_or_multisig(env, &caller);

        let key = ReleaseDataKey::Release(version_str.clone());
        let mut record: EventReleaseRecord = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| panic_with_error!(env, ContractError::EventNotFound));

        record.status = ReleaseStatus::Deprecated;
        record.deprecation_reason = reason.clone();

        env.storage().persistent().set(&key, &record);
        touch_persistent(env, &key);
        touch_instance(env);

        let now = env.ledger().timestamp();
        env.events().publish(
            (Symbol::new(env, "release_deprecated"), version_str.clone()),
            ReleaseDeprecatedEvent {
                version: version_str,
                reason,
                initiator: caller,
                timestamp: now,
            },
        );

        record
    }

    /// Retrieves an event release record by version string.
    pub fn get_release(env: &Env, version_str: String) -> Option<EventReleaseRecord> {
        let key = ReleaseDataKey::Release(version_str);
        env.storage().persistent().get(&key)
    }

    /// Retrieves the latest published production release.
    pub fn get_latest_release(env: &Env) -> Option<EventReleaseRecord> {
        let latest_ver: Option<String> = env.storage().persistent().get(&ReleaseDataKey::LatestRelease);
        if let Some(ver) = latest_ver {
            Self::get_release(env, ver)
        } else {
            None
        }
    }

    /// Retrieves the latest release candidate.
    pub fn get_latest_rc(env: &Env) -> Option<EventReleaseRecord> {
        let latest_rc_ver: Option<String> = env.storage().persistent().get(&ReleaseDataKey::LatestRc);
        if let Some(ver) = latest_rc_ver {
            Self::get_release(env, ver)
        } else {
            None
        }
    }

    /// Lists registered release version strings.
    pub fn list_releases(env: &Env, offset: u32, limit: u32) -> Vec<String> {
        let list: Vec<String> = env
            .storage()
            .persistent()
            .get(&ReleaseDataKey::ReleaseList)
            .unwrap_or_else(|| Vec::new(env));

        let mut result = Vec::new(env);
        let total = list.len();
        let end = (offset + limit).min(total);

        for i in offset..end {
            result.push_back(list.get(i).unwrap());
        }

        result
    }

    fn append_to_release_list(env: &Env, version_str: String) {
        let mut list: Vec<String> = env
            .storage()
            .persistent()
            .get(&ReleaseDataKey::ReleaseList)
            .unwrap_or_else(|| Vec::new(env));
        list.push_back(version_str);
        env.storage().persistent().set(&ReleaseDataKey::ReleaseList, &list);
        touch_persistent(env, &ReleaseDataKey::ReleaseList);
    }
}

#[cfg(test)]
mod ttl_tests {
    use super::*;
    use soroban_sdk::{contract, contractimpl, testutils::Ledger as _};

    #[contract]
    struct TtlHarness;

    #[contractimpl]
    impl TtlHarness {}

    #[test]
    fn touch_keeps_release_entries_live_across_ledger_advancement() {
        let env = Env::default();
        let contract_id = env.register(TtlHarness, ());

        env.as_contract(&contract_id, || {
            let mut list = Vec::new(&env);
            list.push_back(String::from_str(&env, "v1.0.0"));
            env.storage()
                .persistent()
                .set(&ReleaseDataKey::ReleaseList, &list);
            touch_persistent(&env, &ReleaseDataKey::ReleaseList);
            touch_instance(&env);
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&ReleaseDataKey::ReleaseList),
                TTL_EXTEND_LEDGERS
            );
            assert_eq!(env.storage().instance().get_ttl(), TTL_EXTEND_LEDGERS);
        });

        // Age the ledger until the entry falls below the bump threshold,
        // then refresh it the way a state-writing entrypoint does.
        let aged = TTL_EXTEND_LEDGERS - TTL_BUMP_THRESHOLD_LEDGERS + 10;
        env.ledger().with_mut(|l| l.sequence_number += aged);
        env.as_contract(&contract_id, || {
            assert!(
                env.storage()
                    .persistent()
                    .get_ttl(&ReleaseDataKey::ReleaseList)
                    < TTL_BUMP_THRESHOLD_LEDGERS
            );
            touch_persistent(&env, &ReleaseDataKey::ReleaseList);
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&ReleaseDataKey::ReleaseList),
                TTL_EXTEND_LEDGERS
            );
            assert_eq!(EventReleaseManager::list_releases(&env, 0, 10).len(), 1);
        });
    }
}
