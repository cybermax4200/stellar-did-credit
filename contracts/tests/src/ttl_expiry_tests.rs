//! TTL expiry simulation tests (issue #527).
//!
//! # Finding: Soroban testutils **does** enforce TTL expiry
//!
//! Issue #527 asked whether `soroban-sdk`'s test environment simulates storage
//! archival, and to mark the tests `#[ignore]` if it does not. It does â€” so
//! none of these tests are ignored. What it does *not* do is expire entries
//! gracefully. Reading an archived entry **panics**:
//!
//! ```text
//! HostError: Error(Storage, InternalError)
//! [testing-only] Accessed contract data key that has been archived.
//! Important: this error may only appear in tests; in the real network
//! contracts aren't called at all if any archived entry is accessed.
//! ```
//!
//! This contradicts the "graceful default, not panic" outcome the issue
//! hypothesised, and the contradiction is the point: `.get(&key).unwrap_or(d)`
//! does **not** protect a caller from an archived entry. The host rejects the
//! access before `unwrap_or` is ever reached. On the real network the whole
//! invocation is rejected before execution starts, so a `#[should_panic]` test
//! here is the faithful encoding of "this call becomes impossible".
//!
//! # Measured environment (soroban-sdk 22.0.11, `Env::default()`)
//!
//! | Property | Value | Notes |
//! | -------- | ----- | ----- |
//! | `sequence_number` | 0 | tests start at ledger 0 |
//! | `min_temp_entry_ttl` | 16 | |
//! | `min_persistent_entry_ttl` | 4096 | ~5.7 h at 5 s/ledger |
//! | `max_entry_ttl` | 6_312_000 | ceiling for `extend_ttl` |
//!
//! A persistent entry written **without** `extend_ttl` therefore lives only
//! ~4096 ledgers, not the ~30 days the `PERS_TTL_EXTEND` constant suggests.
//!
//! # What these tests establish
//!
//! | Entry | Written with `extend_ttl`? | Lifetime |
//! | ----- | -------------------------- | -------- |
//! | `identity-oracle` `VCAnchors` | yes | 518_400 |
//! | `credit-oracle` `TrustedFeeder` | yes | 518_400 |
//! | `credit-oracle` `Score` | yes | 518_400 |
//! | `credit-oracle` `TxStats` | yes | 518_400 |
//! | `credit-oracle` instance | yes (bumped in `initialize`) | 500_000 |
//! | `revocation-registry` `RegisteredVCIssuer` | yes | 518_400 |
//!
//! Each entry is covered by a pair of tests: one proving the entry survives
//! within its extended TTL, and one pinning that the host still archives it
//! one ledger past that window. The survival tests double as the harness a
//! contributor runs to confirm the contract (not the test) is doing the
//! extension.
//!
//! # Why `keep_instance_alive` appears in every test
//!
//! `credit-oracle` bumps its instance entry to `INSTANCE_BUMP_AMOUNT`
//! (500_000) in `initialize`, which is still shorter than the `PERS_TTL_EXTEND`
//! window the persistent keys under test get (518_400). Without pinning the
//! instance open, a jump to `PERS_TTL_EXTEND` would panic on *instance*
//! archival and tell us nothing about the persistent key we meant to test.
//! `test_credit_oracle_instance_survives_default_ttl_window` covers the
//! instance entry on its own.

#[cfg(test)]
mod tests {
    use credit_oracle::{
        CreditOracle, CreditOracleClient, DataKey as CreditKey, ScoringWeights, TxStats,
    };
    use governance::{DataKey as GovernanceKey, Governance, GovernanceClient};
    use identity_oracle::{DataKey as IdentityKey, IdentityOracle, IdentityOracleClient};
    use revocation_registry::{
        RevocationKey, RevocationRegistry, RevocationRegistryClient, RevocationRegistryError,
    };
    use soroban_sdk::testutils::storage::{Instance as _, Persistent as _};
    use soroban_sdk::testutils::{Address as _, Ledger as _};
    use soroban_sdk::{Address, BytesN, Env};

    /// `min_persistent_entry_ttl` in `Env::default()`; the lifetime an entry
    /// gets when the contract never calls `extend_ttl`.
    const DEFAULT_PERSISTENT_TTL: u32 = 4096;

    /// Mirrors `PERS_TTL_EXTEND` in the contracts (~30 days at 5 s/ledger).
    const PERS_TTL_EXTEND: u32 = 518_400;

    /// Mirrors `PERS_TTL_THRESHOLD` in the contracts (~7 days at 5 s/ledger).
    const PERS_TTL_THRESHOLD: u32 = 120_960;

    /// Mirrors `INSTANCE_BUMP_AMOUNT` in `credit-oracle` (~29 days at 5 s/ledger).
    const INSTANCE_BUMP_AMOUNT: u32 = 500_000;

    /// Substring of the panic raised when an archived entry is accessed.
    const ARCHIVED: &str = "Error(Storage, InternalError)";

    /// Pins a contract's instance entry open so a ledger jump can only archive
    /// the *persistent* key under test. See the module docs.
    fn keep_instance_alive(env: &Env, id: &Address) {
        env.as_contract(id, || {
            env.storage().instance().extend_ttl(6_000_000, 6_000_000);
        });
    }

    fn advance(env: &Env, ledgers: u32) {
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + ledgers);
    }

    // -----------------------------------------------------------------
    // 0. Environment assumptions
    // -----------------------------------------------------------------

    /// Pins the two TTL values every other test reasons about. If a future SDK
    /// bump changes `min_persistent_entry_ttl` or the effect of `extend_ttl`,
    /// this test fails first and explains why the rest did.
    #[test]
    fn test_testutils_ttl_baseline() {
        let env = Env::default();
        env.mock_all_auths();

        assert_eq!(env.ledger().sequence(), 0, "tests start at ledger 0");

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 1,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        );

        env.as_contract(&credit_id, || {
            // register_feeder calls extend_ttl(PERS_TTL_THRESHOLD, PERS_TTL_EXTEND).
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&CreditKey::TrustedFeeder(feeder.clone())),
                PERS_TTL_EXTEND,
                "TrustedFeeder should carry the extended TTL",
            );

            // update_tx_stats calls extend_ttl(PERS_TTL_THRESHOLD, PERS_TTL_EXTEND)
            // right after the write, so TxStats gets the extended TTL too.
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&CreditKey::TxStats(subject.clone())),
                PERS_TTL_EXTEND,
                "TxStats should carry the extended TTL written by update_tx_stats",
            );

            // initialize bumps the instance TTL to INSTANCE_BUMP_AMOUNT.
            assert_eq!(
                env.storage().instance().get_ttl(),
                INSTANCE_BUMP_AMOUNT,
                "credit-oracle bumps its instance TTL in initialize",
            );
        });
    }

    // -----------------------------------------------------------------
    // 1. VC anchors (identity-oracle)
    // -----------------------------------------------------------------

    #[test]
    fn test_issuer_tier_survives_beyond_default_persistent_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        identity.initialize(&admin);
        identity.set_issuer_tier(&admin, &issuer, &175);

        env.as_contract(&id, || {
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&IdentityKey::IssuerTier(issuer.clone())),
                PERS_TTL_EXTEND,
                "setting the tier should extend its persistent storage TTL",
            );
        });
        keep_instance_alive(&env, &id);
        advance(&env, DEFAULT_PERSISTENT_TTL + 1);

        assert_eq!(identity.get_issuer_tier(&issuer), 175);
    }

    fn anchor_one_vc(env: &Env) -> (Address, IdentityOracleClient<'_>, Address) {
        let id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(env, &id);

        let admin = Address::generate(env);
        let issuer = Address::generate(env);
        let subject = Address::generate(env);

        identity.initialize(&admin);
        identity.register_issuer(&issuer);
        identity.anchor_vc(&issuer, &subject, &BytesN::from_array(env, &[9u8; 32]));

        (id, identity, subject)
    }

    /// `anchor_vc` extends `VCAnchors` to PERS_TTL_EXTEND, so the credential is
    /// still verifiable well beyond the 4096-ledger default.
    #[test]
    fn test_vc_anchor_survives_within_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, identity, subject) = anchor_one_vc(&env);
        assert!(identity.is_verified(&subject));

        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND - 1);

        assert!(
            identity.is_verified(&subject),
            "an extended VC anchor must survive up to PERS_TTL_EXTEND",
        );
    }

    /// One ledger past PERS_TTL_EXTEND the anchor is archived. Note the failure
    /// mode: `is_verified` does not return `false`, it panics â€” a consumer
    /// cannot distinguish "no credential" from "credential archived" by calling
    /// it, because the call never returns.
    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_vc_anchor_expires_past_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, identity, subject) = anchor_one_vc(&env);
        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND + 1);

        let _ = identity.is_verified(&subject);
    }

    // -----------------------------------------------------------------
    // 2. TxStats (credit-oracle) â€” extended by update_tx_stats
    // -----------------------------------------------------------------

    fn credit_with_stats(env: &Env) -> (Address, CreditOracleClient<'_>, Address, Address) {
        let id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(env, &id);

        let admin = Address::generate(env);
        let feeder = Address::generate(env);
        let subject = Address::generate(env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 5_000_000_000,
                tx_count_30d: 8,
                avg_counterparties: 10,
            },
        );

        (id, credit, feeder, subject)
    }

    /// `update_tx_stats` extends the TxStats entry to PERS_TTL_EXTEND, so the
    /// same jump that used to archive it (past the 4096-ledger default) now
    /// yields a clean score computation that still reflects the stats.
    #[test]
    fn test_tx_stats_survives_within_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, _feeder, subject) = credit_with_stats(&env);
        keep_instance_alive(&env, &id);

        // Well past the 4096-ledger default, but inside PERS_TTL_EXTEND.
        advance(&env, PERS_TTL_EXTEND - 1);

        let score = credit.compute_score(&subject);
        assert!(
            score > 300,
            "surviving TxStats must still lift the score above the 300 floor, got {}",
            score,
        );
    }

    /// One ledger past PERS_TTL_EXTEND the TxStats entry is archived. As with
    /// every other key, the read panics rather than falling back to the
    /// `unwrap_or` default â€” the extension buys 30 days, not immunity.
    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_tx_stats_expires_past_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, _feeder, subject) = credit_with_stats(&env);
        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND + 1);

        let _ = credit.compute_score(&subject);
    }

    // -----------------------------------------------------------------
    // 3. Score records (credit-oracle)
    // -----------------------------------------------------------------

    fn credit_with_score(env: &Env) -> (Address, CreditOracleClient<'_>, Address) {
        let id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(env, &id);

        let admin = Address::generate(env);
        let subject = Address::generate(env);

        credit.initialize(&admin);
        // No TxStats written, so only the Score entry is under test here.
        credit.compute_score(&subject);

        (id, credit, subject)
    }

    /// `compute_score` extends the Score entry, so `get_score` keeps returning
    /// the record for the full PERS_TTL_EXTEND window.
    #[test]
    fn test_score_survives_within_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, subject) = credit_with_score(&env);
        assert!(credit.get_score(&subject).is_some());

        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND - 1);

        assert!(
            credit.get_score(&subject).is_some(),
            "an extended Score entry must survive up to PERS_TTL_EXTEND",
        );
    }

    /// Issue #527 predicted `get_score` would return `None` after expiry. It
    /// panics instead, so `Option::None` cannot be used to detect archival â€”
    /// `None` only ever means "never computed".
    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_score_expires_past_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, subject) = credit_with_score(&env);
        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND + 1);

        let _ = credit.get_score(&subject);
    }

    // -----------------------------------------------------------------
    // 4. Feeder registration (credit-oracle)
    // -----------------------------------------------------------------

    /// Registers a feeder but writes no TxStats, so `TrustedFeeder` is the only
    /// entry whose expiry these tests can observe. Sharing `credit_with_stats`
    /// here would be a silent trap: TxStats lives 4096 ledgers against
    /// TrustedFeeder's 518_400, so it archives first and every feeder assertion
    /// would really be measuring TxStats.
    fn credit_with_feeder(env: &Env) -> (Address, CreditOracleClient<'_>, Address, Address) {
        let id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(env, &id);

        let admin = Address::generate(env);
        let feeder = Address::generate(env);
        let subject = Address::generate(env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);

        (id, credit, feeder, subject)
    }

    /// `register_feeder` extends `TrustedFeeder`, so authorization holds for
    /// the full window.
    #[test]
    fn test_feeder_authorization_survives_within_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, feeder, subject) = credit_with_feeder(&env);
        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND - 1);

        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 1,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        );
    }

    /// Past the window the feeder is not "no longer authorized" in the sense
    /// issue #527 anticipated â€” the call does not return `FeederNotRegistered`,
    /// it panics on the archived `TrustedFeeder` lookup. Expiry is therefore a
    /// liveness failure, not a permission change, and cannot be handled by a
    /// caller inspecting the error variant.
    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_feeder_authorization_expires_past_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, feeder, subject) = credit_with_feeder(&env);
        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND + 1);

        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 1,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        );
    }

    /// Archival is not read-only: *writing* an archived key panics too, so a
    /// feeder cannot repair an expired entry by pushing fresh data over it.
    /// The feeder flag is pinned open so the TxStats entry under test archives
    /// alone; `update_tx_stats` then panics even though it only ever writes
    /// TxStats â€” the host rejects the access before the contract body runs.
    /// Recovery requires restoring the entry, which no contract function
    /// exposes.
    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_writing_over_an_archived_entry_does_not_repair_it() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, credit, feeder, subject) = credit_with_stats(&env);
        keep_instance_alive(&env, &id);

        // Keep the feeder flag alive so TxStats is the only archived key.
        env.as_contract(&id, || {
            env.storage().persistent().extend_ttl(
                &CreditKey::TrustedFeeder(feeder.clone()),
                6_000_000,
                6_000_000,
            );
        });
        advance(&env, PERS_TTL_EXTEND + 1);

        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 42,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        );
    }

    // -----------------------------------------------------------------
    // 5. Instance TTL (credit-oracle)
    // -----------------------------------------------------------------

    /// credit-oracle bumps its instance TTL in `initialize` to
    /// `INSTANCE_BUMP_AMOUNT` (500_000), so its instance entry â€” holding
    /// `Admin`, `Config`, and every other singleton â€” survives an idle period
    /// past the default 4096-ledger window that used to archive the whole
    /// contract.
    #[test]
    fn test_credit_oracle_instance_survives_default_ttl_window() {
        let env = Env::default();
        env.mock_all_auths();

        let id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        // Deliberately NOT calling keep_instance_alive: the bump in
        // `initialize`, not the test, must keep the instance alive.
        advance(&env, DEFAULT_PERSISTENT_TTL + 1);

        // A subject with no history scores the floor; the point is that the
        // call returns at all instead of panicking on an archived instance.
        assert_eq!(credit.compute_score(&subject), 300);
    }

    /// Issue #1323: on a healthy deployment with no disputes, nothing bumped
    /// the credit-oracle instance TTL after `initialize`, so the whole
    /// instance (Admin, Config, IdentityOracleId, GovernanceId, counters,
    /// StorageVersion) could archive ~29 days in. `maintain_storage` must
    /// restore the instance TTL once it drops below the bump threshold, and
    /// the contract must still answer well past the original expiry ledger.
    #[test]
    fn test_credit_oracle_maintain_storage_extends_instance_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &id);
        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        // Idle until the remaining instance TTL is below the 5_000-ledger
        // bump threshold (500_000 - 496_000 = 4_000 remaining).
        advance(&env, INSTANCE_BUMP_AMOUNT - 4_000);
        env.as_contract(&id, || {
            assert_eq!(env.storage().instance().get_ttl(), 4_000);
        });

        credit.maintain_storage();
        env.as_contract(&id, || {
            assert_eq!(
                env.storage().instance().get_ttl(),
                INSTANCE_BUMP_AMOUNT,
                "maintain_storage should restore the instance TTL",
            );
        });

        // Past the ledger where the instance would have archived without
        // maintenance (500_000), the oracle still answers.
        advance(&env, INSTANCE_BUMP_AMOUNT - 1);
        assert_eq!(credit.compute_score(&subject), 300);
        assert_eq!(credit.get_admin(), Some(admin));
    }

    /// Issue #1323: admin/governance mutators extend the instance TTL too,
    /// so routine admin activity (here `register_feeder`) keeps an otherwise
    /// idle oracle from archiving without a separate maintenance call.
    #[test]
    fn test_credit_oracle_admin_mutator_extends_instance_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &id);
        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        credit.initialize(&admin);

        advance(&env, INSTANCE_BUMP_AMOUNT - 4_000);
        credit.register_feeder(&admin, &feeder);
        env.as_contract(&id, || {
            assert_eq!(
                env.storage().instance().get_ttl(),
                INSTANCE_BUMP_AMOUNT,
                "register_feeder should restore the instance TTL",
            );
        });

        advance(&env, INSTANCE_BUMP_AMOUNT - 1);
        assert_eq!(credit.get_admin(), Some(admin));
    }

    /// Counterpart to the test above: identity-oracle also bumps its instance
    /// TTL (INSTANCE_BUMP_AMOUNT = 500_000) on admin calls, so it survives the
    /// same jump. The two tests together isolate the instance bump rather than
    /// the environment.
    #[test]
    fn test_identity_oracle_instance_survives_default_ttl_window() {
        let env = Env::default();
        env.mock_all_auths();

        let (_id, identity, subject) = anchor_one_vc(&env);

        // Same jump as the credit-oracle survival test, no manual pinning.
        advance(&env, DEFAULT_PERSISTENT_TTL + 1);

        assert!(
            identity.is_verified(&subject),
            "identity-oracle bumps its instance TTL, so it survives this jump",
        );
    }

    /// Governance bumps its instance TTL during initialization, so proposal
    /// lookup remains available after the contract sits idle past the default
    /// instance TTL window.
    #[test]
    fn test_governance_instance_ttl_survives_idle() {
        let env = Env::default();
        env.mock_all_auths();

        let governance_id = env.register(Governance, ());
        let governance = GovernanceClient::new(&env, &governance_id);
        let admin = Address::generate(&env);
        let proposer = Address::generate(&env);
        let credit_oracle = Address::generate(&env);

        governance.initialize(&admin, &credit_oracle, &100);
        let metadata_cid = soroban_sdk::String::from_str(&env, "ipfs://QmDefaultMetadataCID");
        let proposal_id = governance.create_proposal(
            &proposer,
            &ScoringWeights {
                vc_weight: 50,
                tx_weight: 20,
                repayment_weight: 30,
            },
            &100,
            &0,
            &metadata_cid,
        );
        assert_eq!(proposal_id, 1);

        advance(&env, 5_001);

        assert!(governance.get_proposal(&proposal_id).is_some());
    }

    #[test]
    fn test_proposal_and_proposer_survive_long_lifecycle_and_refresh_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let governance_id = env.register(Governance, ());
        let credit = CreditOracleClient::new(&env, &credit_id);
        let governance = GovernanceClient::new(&env, &governance_id);

        let admin = Address::generate(&env);
        let guardian = Address::generate(&env);
        let proposer = Address::generate(&env);
        let voter = Address::generate(&env);

        credit.initialize(&admin);
        governance.initialize(&admin, &credit_id, &100);
        credit.propose_new_admin(&governance_id);
        governance.accept_oracle_admin();
        governance.set_guardian(&admin, &guardian);
        governance.register_voter(&admin, &voter, &100);

        keep_instance_alive(&env, &credit_id);
        keep_instance_alive(&env, &governance_id);

        let weights = ScoringWeights {
            vc_weight: 50,
            tx_weight: 20,
            repayment_weight: 30,
        };
        let metadata_cid = soroban_sdk::String::from_str(&env, "ipfs://QmLongLifecycleProposal");

        // 1. Create -> vote (within threshold) -> execute (past initial PERS_TTL_EXTEND).
        let p1 = governance.create_proposal(&proposer, &weights, &450_000, &150_000, &metadata_cid);
        advance(&env, 400_000);
        governance.vote(&voter, &p1, &true, &100);

        // Total elapsed since creation: 800_000 > PERS_TTL_EXTEND (518_400).
        // At ledger 800_000, remaining TTL from vote's extension (918_400) is 118_400 <= PERS_TTL_THRESHOLD,
        // so `execute` refreshes Proposal(p1) and Proposer(p1) to 800_000 + 518_400 = 1_318_400.
        advance(&env, 400_000);
        governance.execute(&p1);
        assert!(governance.get_proposal(&p1).unwrap().executed);

        // Advance another 400_000 ledgers to 1_200_000 (past 918_400, within 1_318_400).
        advance(&env, 400_000);
        assert!(governance.get_proposal(&p1).unwrap().executed);
        env.as_contract(&governance_id, || {
            assert!(env
                .storage()
                .persistent()
                .has(&GovernanceKey::Proposer(p1)));
        });

        // 2. cancel_proposal refreshes TTL past initial creation window.
        let p2 = governance.create_proposal(&proposer, &weights, &600_000, &0, &metadata_cid);
        advance(&env, 400_000);
        governance.cancel_proposal(&proposer, &p2);
        advance(&env, 200_000);
        assert!(governance.get_proposal(&p2).unwrap().cancelled);
        env.as_contract(&governance_id, || {
            assert!(env
                .storage()
                .persistent()
                .has(&GovernanceKey::Proposer(p2)));
        });

        // 3. emergency_veto refreshes TTL past initial creation window.
        let p3 = governance.create_proposal(&proposer, &weights, &600_000, &0, &metadata_cid);
        advance(&env, 400_000);
        let reason = soroban_sdk::String::from_str(&env, "compromised vote");
        governance.emergency_veto(&guardian, &p3, &reason);
        advance(&env, 200_000);
        assert!(governance.get_proposal(&p3).unwrap().cancelled);
        env.as_contract(&governance_id, || {
            assert!(env
                .storage()
                .persistent()
                .has(&GovernanceKey::Proposer(p3)));
        });
    }

    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_proposal_archives_past_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let governance_id = env.register(Governance, ());
        let governance = GovernanceClient::new(&env, &governance_id);
        let admin = Address::generate(&env);
        let proposer = Address::generate(&env);
        let credit_oracle = Address::generate(&env);

        governance.initialize(&admin, &credit_oracle, &100);
        keep_instance_alive(&env, &governance_id);

        let metadata_cid = soroban_sdk::String::from_str(&env, "ipfs://QmProposalArchival");
        let proposal_id = governance.create_proposal(
            &proposer,
            &ScoringWeights {
                vc_weight: 50,
                tx_weight: 20,
                repayment_weight: 30,
            },
            &100,
            &0,
            &metadata_cid,
        );

        advance(&env, PERS_TTL_EXTEND + 1);
        let _ = governance.get_proposal(&proposal_id);
    }

    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn test_proposer_archives_past_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let governance_id = env.register(Governance, ());
        let governance = GovernanceClient::new(&env, &governance_id);
        let admin = Address::generate(&env);
        let proposer = Address::generate(&env);
        let credit_oracle = Address::generate(&env);

        governance.initialize(&admin, &credit_oracle, &100);
        keep_instance_alive(&env, &governance_id);

        let metadata_cid = soroban_sdk::String::from_str(&env, "ipfs://QmProposerArchival");
        let proposal_id = governance.create_proposal(
            &proposer,
            &ScoringWeights {
                vc_weight: 50,
                tx_weight: 20,
                repayment_weight: 30,
            },
            &100,
            &0,
            &metadata_cid,
        );

        advance(&env, PERS_TTL_EXTEND + 1);
        env.as_contract(&governance_id, || {
            let _ = env
                .storage()
                .persistent()
                .has(&GovernanceKey::Proposer(proposal_id));
        });
    }

    // -----------------------------------------------------------------
    // 6. Registered VC issuer (revocation-registry)
    // -----------------------------------------------------------------

    fn registry_with_revocation(
        env: &Env,
    ) -> (
        Address,
        RevocationRegistryClient<'_>,
        Address,
        Address,
        BytesN<32>,
    ) {
        let id = env.register(RevocationRegistry, ());
        let registry = RevocationRegistryClient::new(env, &id);

        let admin = Address::generate(env);
        let issuer = Address::generate(env);
        let subject = Address::generate(env);
        let vc_hash = BytesN::from_array(env, &[7u8; 32]);

        registry.initialize(&admin);
        // No identity oracle is linked, so the signing issuer claims the hash
        // and `RegisteredVCIssuer` is written by this call.
        registry.revoke_with_reason(&issuer, &subject, &vc_hash, &1);

        (id, registry, issuer, subject, vc_hash)
    }

    /// `revoke_with_reason` extends `RegisteredVCIssuer` to PERS_TTL_EXTEND, so
    /// issuer ownership of the hash is still enforced well past the
    /// 4096-ledger default: a different issuer revoking the same hash is
    /// rejected with `IssuerMismatch` instead of the call panicking on an
    /// archived ownership entry (or, worse, claiming the hash).
    #[test]
    fn test_registered_vc_issuer_survives_within_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, registry, _issuer, subject, vc_hash) = registry_with_revocation(&env);
        env.as_contract(&id, || {
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&RevocationKey::RegisteredVCIssuer(vc_hash.clone())),
                PERS_TTL_EXTEND,
                "revoke_with_reason should extend the RegisteredVCIssuer TTL",
            );
        });

        keep_instance_alive(&env, &id);
        advance(&env, PERS_TTL_EXTEND - 1);

        let other_issuer = Address::generate(&env);
        assert_eq!(
            registry.try_revoke_with_reason(&other_issuer, &subject, &vc_hash, &1),
            Err(Ok(RevocationRegistryError::IssuerMismatch)),
            "ownership must survive past the 4096-ledger default",
        );
    }

    /// `batch_revoke` extends `RegisteredVCIssuer` the same way, so hashes
    /// claimed through the batch path keep their ownership protection past
    /// the 4096-ledger default too.
    #[test]
    fn test_registered_vc_issuer_batch_revoke_extends_ttl() {
        let env = Env::default();
        env.mock_all_auths();

        let id = env.register(RevocationRegistry, ());
        let registry = RevocationRegistryClient::new(&env, &id);

        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[8u8; 32]);

        registry.initialize(&admin);
        let mut hashes = soroban_sdk::Vec::new(&env);
        hashes.push_back(vc_hash.clone());
        registry.batch_revoke(&issuer, &hashes);

        env.as_contract(&id, || {
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&RevocationKey::RegisteredVCIssuer(vc_hash.clone())),
                PERS_TTL_EXTEND,
                "batch_revoke should extend the RegisteredVCIssuer TTL",
            );
        });

        keep_instance_alive(&env, &id);
        advance(&env, DEFAULT_PERSISTENT_TTL + 1);

        let other_issuer = Address::generate(&env);
        assert_eq!(
            registry.try_revoke_with_reason(&other_issuer, &subject, &vc_hash, &1),
            Err(Ok(RevocationRegistryError::IssuerMismatch)),
            "batch-claimed ownership must survive past the 4096-ledger default",
        );
    }

    /// Guards the assumption the whole module rests on: if a future SDK ever
    /// stops enforcing archival, this test starts failing and issue #527's
    /// `#[ignore]` fallback becomes the correct response.
    #[test]
    fn test_archived_entry_access_is_enforced_not_silently_ignored() {
        let env = Env::default();
        env.mock_all_auths();

        let (id, _credit, _feeder, subject) = credit_with_stats(&env);
        keep_instance_alive(&env, &id);
        // Past the extended TxStats TTL, so the entry is genuinely archived.
        advance(&env, PERS_TTL_EXTEND + 1);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            env.as_contract(&id, || {
                env.storage()
                    .persistent()
                    .has(&CreditKey::TxStats(subject.clone()))
            })
        }));

        let err = result.expect_err("testutils must enforce TTL archival");
        let msg = err
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| err.downcast_ref::<&str>().map(|s| (*s).to_string()))
            .unwrap_or_default();
        assert!(
            msg.contains(ARCHIVED),
            "expected an archival panic, got: {}",
            msg,
        );
    }
}
