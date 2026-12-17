#[cfg(test)]
mod tests {
    use credit_oracle::{
        CreditOracle, CreditOracleClient, CreditOracleError, DataKey, DisputeStats, DisputeStatus,
        ProtocolMetrics, RepaymentEntry, RepaymentRecord, RepaymentRecordV1, ScoringWeights,
        SubjectTxStatsEntry, TxStats, MAX_BATCH_SIZE,
    };
    use governance::{Governance, GovernanceClient, GovernanceError};
    use identity_oracle::{IdentityOracle, IdentityOracleClient, IdentityOracleError};
    use revocation_registry::{
        BatchRevocationEntry, RevocationReason, RevocationRegistry, RevocationRegistryClient,
        RevocationRegistryError,
    };
    use soroban_sdk::{
        contract, contractimpl, symbol_short,
        testutils::{Address as _, Events, Ledger as _},
        Address, BytesN, Env, String, Symbol, TryIntoVal,
    };

    fn test_cid(env: &Env) -> String {
        String::from_str(env, "ipfs://QmDefaultMetadataCID123456789")
    }

    #[test]
    fn test_score_freshness_enforcement() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);

        // Initialize identity-oracle and verify Init event
        identity.initialize(&admin);
        let events = env.events().all();
        let id_events: Vec<_> = events
            .iter()
            .filter(|(id, _, _)| *id == identity_id)
            .collect();
        assert_eq!(id_events.len(), 1, "identity-oracle should emit 1 event");
        let (_, topics, data) = &id_events[0];
        assert_eq!(topics.len(), 1);
        let topic0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic0, Symbol::new(&env, "Initialized"));
        let event_admin: soroban_sdk::Address = data.clone().try_into_val(&env).unwrap();
        assert_eq!(
            event_admin, admin,
            "Initialized event admin mismatch for identity-oracle"
        );

        // Initialize credit-oracle and verify Initialized event
        credit.initialize(&admin);
        let events = env.events().all();
        let credit_events: Vec<_> = events
            .iter()
            .filter(|(id, _, _)| *id == credit_id)
            .collect();
        assert_eq!(credit_events.len(), 1, "credit-oracle should emit 1 event");
        let (_, topics, data) = &credit_events[0];
        assert_eq!(topics.len(), 1);
        let topic1: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic1, Symbol::new(&env, "Initialized"));
        let event_admin: soroban_sdk::Address = data.clone().try_into_val(&env).unwrap();
        assert_eq!(
            event_admin, admin,
            "Initialized event admin mismatch for credit-oracle"
        );

        // Initialize revocation-registry and verify Initialized event
        revocation.initialize(&admin);
        let events = env.events().all();
        let rev_events: Vec<_> = events
            .iter()
            .filter(|(id, _, _)| *id == revocation_id)
            .collect();
        assert_eq!(
            rev_events.len(),
            1,
            "revocation-registry should emit 1 event"
        );
        let (_, topics, data) = &rev_events[0];
        assert_eq!(topics.len(), 1);
        let topic2: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic2, Symbol::new(&env, "Initialized"));
        let event_admin: soroban_sdk::Address = data.clone().try_into_val(&env).unwrap();
        assert_eq!(
            event_admin, admin,
            "Initialized event admin mismatch for revocation-registry"
        );

        // Issue #665: governance contract must also emit an Initialized event
        // with the admin and credit-oracle target addresses so off-chain
        // indexers can detect deployments before the first admin action.
        let gov_id = env.register(Governance, ());
        let gov = GovernanceClient::new(&env, &gov_id);
        gov.initialize(&admin, &credit_id, &100i128);

        let events = env.events().all();
        let gov_events: Vec<_> = events.iter().filter(|(id, _, _)| *id == gov_id).collect();
        assert_eq!(
            gov_events.len(),
            1,
            "governance contract should emit exactly 1 event on initialize"
        );
        let (_, topics, data) = &gov_events[0];
        assert_eq!(
            topics.len(),
            1,
            "topic count mismatch for governance Initialized"
        );
        let gov_topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(
            gov_topic,
            Symbol::new(&env, "Initialized"),
            "governance Initialized event topic mismatch"
        );

        let event_payload: (soroban_sdk::Address, soroban_sdk::Address) =
            data.clone().try_into_val(&env).unwrap();
        assert_eq!(
            event_payload.0, admin,
            "governance Initialized event admin mismatch"
        );
        assert_eq!(
            event_payload.1, credit_id,
            "governance Initialized event credit_oracle mismatch"
        );
    }

    #[test]
    fn test_record_repayment_accumulates_total_repaid() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_lender(&admin, &lender);

        credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        credit.record_repayment(&lender, &subject, &250_000_000i128, &false);

        let record: RepaymentRecord = env.as_contract(&credit_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject.clone()))
                .unwrap()
        });

        assert_eq!(record.on_time_count, 1);
        assert_eq!(record.total_count, 2);
        assert_eq!(record.total_repaid, 350_000_000);
    }

    #[test]
    fn test_batch_record_repayments_matches_sequential_calls() {
        let env = Env::default();
        env.mock_all_auths();

        let batch_id = env.register_contract(None, CreditOracle);
        let sequential_id = env.register_contract(None, CreditOracle);
        let batch = CreditOracleClient::new(&env, &batch_id);
        let sequential = CreditOracleClient::new(&env, &sequential_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        batch.initialize(&admin);
        sequential.initialize(&admin);
        batch.register_lender(&admin, &lender);
        sequential.register_lender(&admin, &lender);

        let subjects = [
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
        ];
        let mut entries = soroban_sdk::Vec::new(&env);
        for i in 0..MAX_BATCH_SIZE {
            entries.push_back(RepaymentEntry {
                subject: subjects[(i % subjects.len() as u32) as usize].clone(),
                amount: i as i128 + 1,
                on_time: i % 3 != 0,
            });
        }

        env.events().all();
        batch.batch_record_repayments(&lender, &entries);
        let events = env.events().all();
        let mut repayment_event_count = 0;
        for i in 0..events.len() {
            let (event_contract, topics, data) = events.get(i).unwrap();
            if event_contract != batch_id || topics.len() != 3 {
                continue;
            }
            let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if topic == Symbol::new(&env, "RepaymentRecorded") {
                // Same schema as `record_repayment`: subject and lender are
                // topics, (amount, on_time) is the data payload.
                let event_subject: Address =
                    topics.get(1).unwrap().try_into_val(&env).unwrap();
                let event_lender: Address =
                    topics.get(2).unwrap().try_into_val(&env).unwrap();
                let (event_amount, event_on_time): (i128, bool) =
                    data.try_into_val(&env).unwrap();
                let expected_entry = entries.get(repayment_event_count).unwrap();
                assert_eq!(event_lender, lender);
                assert_eq!(event_subject, expected_entry.subject);
                assert_eq!(event_amount, expected_entry.amount);
                assert_eq!(event_on_time, expected_entry.on_time);
                repayment_event_count += 1;
            }
        }
        assert_eq!(repayment_event_count, MAX_BATCH_SIZE);

        for entry in entries.iter() {
            sequential.record_repayment(&lender, &entry.subject, &entry.amount, &entry.on_time);
        }

        for subject in subjects.iter() {
            let batch_record: RepaymentRecord = env.as_contract(&batch_id, || {
                env.storage()
                    .persistent()
                    .get(&DataKey::RepaymentRecord(subject.clone()))
                    .unwrap()
            });
            let sequential_record: RepaymentRecord = env.as_contract(&sequential_id, || {
                env.storage()
                    .persistent()
                    .get(&DataKey::RepaymentRecord(subject.clone()))
                    .unwrap()
            });
            assert_eq!(batch_record.on_time_count, sequential_record.on_time_count);
            assert_eq!(batch_record.total_count, sequential_record.total_count);
            assert_eq!(batch_record.total_repaid, sequential_record.total_repaid);
        }
        assert_eq!(
            batch.get_protocol_stats().total_repayments_recorded,
            MAX_BATCH_SIZE as u64
        );
        assert_eq!(
            batch.get_protocol_stats().total_repayments_recorded,
            sequential.get_protocol_stats().total_repayments_recorded
        );
        assert_eq!(
            batch.get_protocol_metrics().total_repayments_count,
            MAX_BATCH_SIZE as u64
        );
        assert_eq!(
            batch.get_protocol_metrics().total_repayments_count,
            sequential.get_protocol_metrics().total_repayments_count
        );
    }

    #[test]
    fn test_batch_record_repayments_rejects_oversized_and_invalid_batches() {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register_contract(None, CreditOracle);
        let credit = CreditOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        credit.initialize(&admin);
        credit.register_lender(&admin, &lender);

        let mut oversized = soroban_sdk::Vec::new(&env);
        for _ in 0..=MAX_BATCH_SIZE {
            oversized.push_back(RepaymentEntry {
                subject: Address::generate(&env),
                amount: 1,
                on_time: true,
            });
        }
        assert_eq!(
            credit.try_batch_record_repayments(&lender, &oversized),
            Err(Ok(CreditOracleError::BatchTooLarge))
        );

        let valid_subject = Address::generate(&env);
        let invalid_subject = Address::generate(&env);
        let mut invalid_batch = soroban_sdk::Vec::new(&env);
        invalid_batch.push_back(RepaymentEntry {
            subject: valid_subject.clone(),
            amount: 10,
            on_time: true,
        });
        invalid_batch.push_back(RepaymentEntry {
            subject: invalid_subject.clone(),
            amount: 0,
            on_time: false,
        });
        assert_eq!(
            credit.try_batch_record_repayments(&lender, &invalid_batch),
            Err(Ok(CreditOracleError::InvalidAmount))
        );

        let valid_record: Option<RepaymentRecord> = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(valid_subject))
        });
        let invalid_record: Option<RepaymentRecord> = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(invalid_subject))
        });
        assert!(valid_record.is_none());
        assert!(invalid_record.is_none());
        assert_eq!(credit.get_protocol_stats().total_repayments_recorded, 0);
    }

    #[test]
    fn test_full_protocol_flow() {
        // 1. Create Env with mock_all_auths
        let env = Env::default();
        env.mock_all_auths();

        // 2. Register and initialize all 3 contracts
        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let _revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let revocation = RevocationRegistryClient::new(&env, &_revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        revocation.initialize(&admin);

        // 3. Register an issuer in identity-oracle
        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        // 4. Call anchor_did for a test subject
        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDID");
        identity.anchor_did(&subject, &cid);

        let retrieved_cid = identity
            .get_did_document(&subject)
            .expect("DID doc should exist");
        assert_eq!(retrieved_cid, cid);

        // 5. Call anchor_vc for the subject with a test hash
        let vc_hash = BytesN::from_array(&env, &[42u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        // 6. Assert is_verified returns true
        assert!(identity.is_verified(&subject));

        // 7. Register a lender and feeder in credit-oracle
        let lender = Address::generate(&env);
        let feeder = Address::generate(&env);
        credit.register_lender(&admin, &lender);
        credit.register_feeder(&admin, &feeder);

        // 8. Call set_vc_count(subject, 1)
        credit.set_vc_count(&feeder, &subject, &1);

        // 9. Call update_tx_stats with volume_30d = 500_000_000 stroops
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );

        // 10. Call record_repayment 5 times on_time=true
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }

        // 11. Call compute_score
        let score = credit.compute_score(&subject);

        // 12. Assert score > 300
        assert!(score > 300, "expected score > 300, got {}", score);

        // 13. Assert score <= 850
        assert!(score <= 850, "expected score <= 850, got {}", score);
    }

    #[test]
    fn test_cross_contract_vc_count() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDID");
        identity.anchor_did(&subject, &cid);

        let vc_hash = BytesN::from_array(&env, &[7u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        // Configure credit-oracle to call identity-oracle directly
        credit.set_identity_oracle(&admin, &identity_id);

        // Do not set cached VcCount; compute_score should read identity-oracle
        let score_live = credit.compute_score(&subject);
        assert!(
            score_live > 300,
            "expected live score > 300, got {}",
            score_live
        );

        // Now set the cached value to 0 to ensure the cross-contract path is used
        let feeder = Address::generate(&env);
        credit.register_feeder(&admin, &feeder);
        credit.set_vc_count(&feeder, &subject, &0);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let score_after_cached_zero = credit.compute_score(&subject);
        assert_eq!(
            score_live, score_after_cached_zero,
            "expected compute_score to prefer identity-oracle over cached VcCount"
        );
    }

    #[test]
    fn test_revoked_vc_lowers_score() {
        let env = Env::default();
        env.mock_all_auths();

        // Setup: register and initialize all 3 contracts
        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let _revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        _revocation.initialize(&admin);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDID");
        identity.anchor_did(&subject, &cid);

        let vc_hash = BytesN::from_array(&env, &[99u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        let lender = Address::generate(&env);
        let feeder = Address::generate(&env);
        credit.register_lender(&admin, &lender);
        credit.register_feeder(&admin, &feeder);

        // 1. Get initial score with vc_count = 1
        credit.set_vc_count(&feeder, &subject, &1);
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }
        let initial_score = credit.compute_score(&subject);
        assert!(
            initial_score > 300,
            "expected initial_score > 300, got {}",
            initial_score
        );

        // 2. Revoke the VC on identity-oracle
        identity.mark_vc_revoked(&issuer, &subject, &vc_hash);

        // 3. Assert is_verified returns false
        assert!(!identity.is_verified(&subject));

        // 4. Update vc_count to 0 and recompute score
        credit.set_vc_count(&feeder, &subject, &0);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let new_score = credit.compute_score(&subject);

        // 5. Assert new score < initial score
        assert!(
            new_score < initial_score,
            "expected new_score ({}) < initial_score ({})",
            new_score,
            initial_score
        );
    }

    #[test]
    fn test_issuer_delegate_credential_management() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let admin = Address::generate(&env);
        identity.initialize(&admin);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let primary_hash = BytesN::from_array(&env, &[1u8; 32]);
        identity.anchor_vc(&issuer, &subject, &primary_hash);
        assert!(identity.is_verified(&subject));
        identity.mark_vc_revoked(&issuer, &subject, &primary_hash);
        assert!(!identity.is_verified(&subject));

        let delegate_one = Address::generate(&env);
        let delegate_two = Address::generate(&env);
        let unauthorized = Address::generate(&env);

        assert_eq!(
            identity.try_add_issuer_delegate(&issuer, &issuer),
            Err(Ok(IdentityOracleError::InvalidIssuerDelegate))
        );
        identity.add_issuer_delegate(&issuer, &delegate_one);
        identity.add_issuer_delegate(&issuer, &delegate_two);
        assert_eq!(
            identity.try_add_issuer_delegate(&issuer, &delegate_one),
            Err(Ok(IdentityOracleError::IssuerDelegateAlreadyExists))
        );
        assert_eq!(
            identity.try_remove_issuer_delegate(&issuer, &unauthorized),
            Err(Ok(IdentityOracleError::IssuerDelegateNotFound))
        );

        let unauthorized_anchor_hash = BytesN::from_array(&env, &[2u8; 32]);
        let unauthorized_revoke_hash = BytesN::from_array(&env, &[3u8; 32]);
        identity.anchor_vc(&issuer, &subject, &unauthorized_revoke_hash);
        assert_eq!(
            identity.try_anchor_vc_as_delegate(
                &issuer,
                &unauthorized,
                &subject,
                &unauthorized_anchor_hash
            ),
            Err(Ok(IdentityOracleError::NotAuthorized))
        );
        assert_eq!(
            identity.try_mark_vc_revoked_as_delegate(
                &issuer,
                &unauthorized,
                &subject,
                &unauthorized_revoke_hash
            ),
            Err(Ok(IdentityOracleError::NotAuthorized))
        );

        let other_issuer = Address::generate(&env);
        identity.register_issuer(&other_issuer);
        let other_issuer_hash = BytesN::from_array(&env, &[8u8; 32]);
        identity.anchor_vc(&other_issuer, &subject, &other_issuer_hash);
        assert_eq!(
            identity.try_mark_vc_revoked_as_delegate(
                &other_issuer,
                &delegate_one,
                &subject,
                &other_issuer_hash
            ),
            Err(Ok(IdentityOracleError::NotAuthorized))
        );

        let delegate_one_hash = BytesN::from_array(&env, &[4u8; 32]);
        let delegate_two_hash = BytesN::from_array(&env, &[5u8; 32]);
        identity.anchor_vc_as_delegate(
            &issuer,
            &delegate_one,
            &subject,
            &delegate_one_hash,
        );
        identity.anchor_vc_as_delegate(
            &issuer,
            &delegate_two,
            &subject,
            &delegate_two_hash,
        );

        let records = identity.get_vc_details(&subject);
        assert!(records
            .iter()
            .any(|record| record.vc_hash == delegate_one_hash && record.issuer == issuer));
        assert!(records
            .iter()
            .any(|record| record.vc_hash == delegate_two_hash && record.issuer == issuer));

        identity.remove_issuer_delegate(&issuer, &delegate_one);
        assert_eq!(
            identity.try_anchor_vc_as_delegate(
                &issuer,
                &delegate_one,
                &subject,
                &BytesN::from_array(&env, &[6u8; 32])
            ),
            Err(Ok(IdentityOracleError::NotAuthorized))
        );
        assert_eq!(
            identity.try_mark_vc_revoked_as_delegate(
                &issuer,
                &delegate_one,
                &subject,
                &delegate_one_hash
            ),
            Err(Ok(IdentityOracleError::NotAuthorized))
        );

        identity.mark_vc_revoked_as_delegate(
            &issuer,
            &delegate_two,
            &subject,
            &delegate_two_hash,
        );
        assert!(!identity.verify_vc(&subject, &delegate_two_hash));
        assert!(identity.verify_vc(&subject, &delegate_one_hash));

        // Even a configured delegate must provide its own Soroban auth.
        env.mock_auths(&[]);
        assert!(identity
            .try_anchor_vc_as_delegate(
                &issuer,
                &delegate_two,
                &subject,
                &BytesN::from_array(&env, &[7u8; 32])
            )
            .is_err());
        assert!(identity
            .try_add_issuer_delegate(&issuer, &unauthorized)
            .is_err());
        assert!(identity
            .try_remove_issuer_delegate(&issuer, &delegate_two)
            .is_err());
    }

    #[test]
    fn test_set_identity_oracle_rejects_invalid_contract() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let bad_address = Address::generate(&env);

        identity.initialize(&admin);
        credit.initialize(&admin);

        let result = credit.try_set_identity_oracle(&admin, &bad_address);
        assert_eq!(result, Err(Ok(CreditOracleError::InvalidIdentityOracle)));
    }

    #[test]
    fn test_set_revocation_registry_rejects_invalid_contract() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        let bad_address = Address::generate(&env);

        identity.initialize(&admin);
        revocation.initialize(&admin);

        let result = identity.try_set_revocation_registry(&bad_address);
        assert_eq!(
            result,
            Err(Ok(IdentityOracleError::InvalidRevocationRegistry))
        );
    }

    #[test]
    fn test_linked_registry_rejects_untrusted_hash_claims() {
        let env = Env::default();
        env.mock_all_auths();
        let identity_id = env.register(IdentityOracle, ());
        let registry_id = env.register(RevocationRegistry, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let registry = RevocationRegistryClient::new(&env, &registry_id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let attacker = Address::generate(&env);
        let subject = Address::generate(&env);
        let single_hash = BytesN::from_array(&env, &[31; 32]);
        let batch_hash = BytesN::from_array(&env, &[32; 32]);
        let batch = soroban_sdk::vec![&env, batch_hash.clone()];
        identity.initialize(&admin);
        registry.initialize(&admin);
        registry.set_identity_oracle(&identity_id);
        identity.register_issuer(&issuer);
        assert!(identity.is_trusted_issuer(&issuer));
        assert!(!identity.is_trusted_issuer(&attacker));
        identity.anchor_vc(&issuer, &subject, &single_hash);

        assert_eq!(
            registry.try_revoke_with_reason(&attacker, &subject, &single_hash, &1),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert_eq!(
            registry.try_batch_revoke(&attacker, &batch),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert!(!registry.is_revoked(&single_hash));
        assert!(!registry.is_revoked(&batch_hash));
        assert_eq!(registry.get_revocation_record(&single_hash), None);
        assert_eq!(registry.get_revocation_record(&batch_hash), None);
        assert_eq!(registry.get_revocation_count(&attacker), 0);
        registry.revoke_with_reason(&issuer, &subject, &single_hash, &1);
        registry.batch_revoke(&issuer, &batch);
        assert_eq!(
            registry.get_revocation_record(&single_hash),
            Some(issuer.clone())
        );
        assert_eq!(
            registry.get_revocation_record(&batch_hash),
            Some(issuer.clone())
        );
        identity.deregister_issuer(&issuer);
        assert!(!identity.is_trusted_issuer(&issuer));
        let another_hash = BytesN::from_array(&env, &[33; 32]);
        assert_eq!(
            registry.try_batch_revoke(&issuer, &soroban_sdk::vec![&env, another_hash.clone()]),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert!(!registry.is_revoked(&another_hash));
    }

    #[test]
    fn test_revocation_registry_identity_oracle_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);

        // Link identity-oracle to revocation-registry
        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[123u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        // Assert verified initially
        assert!(identity.is_verified(&subject));

        // Revoke via revocation-registry
        revocation.revoke(&issuer, &subject, &vc_hash);

        // Verify that is_revoked returns true on the registry
        assert!(revocation.is_revoked(&vc_hash));

        // Verify that identity-oracle verify_vc returns false
        assert!(!identity.verify_vc(&subject, &vc_hash));

        // Also verify that is_verified and get_active_vc_count correctly reflect the revocation
        assert!(!identity.is_verified(&subject));
        assert_eq!(identity.get_active_vc_count(&subject), 0);

        // The subject forwarded to revoke() enables the per-subject revoked list
        assert_eq!(
            identity.list_revoked_for_subject(&subject),
            soroban_sdk::vec![&env, vc_hash.clone()]
        );
    }

    #[test]
    fn test_revocation_reason_codes_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let revocation_id = env.register_contract(None, RevocationRegistry);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let default_hash = BytesN::from_array(&env, &[124u8; 32]);
        let reason_hash = BytesN::from_array(&env, &[125u8; 32]);

        revocation.initialize(&admin);
        env.events().all();

        revocation.revoke(&issuer, &subject, &default_hash);
        assert_eq!(
            revocation.get_revocation_reason(&default_hash),
            Some(RevocationReason::Unspecified as u32)
        );

        revocation.revoke_with_reason(
            &issuer,
            &subject,
            &reason_hash,
            &(RevocationReason::Superseded as u32),
        );
        let events = env.events().all();
        assert_eq!(
            revocation.get_revocation_reason(&reason_hash),
            Some(RevocationReason::Superseded as u32)
        );

        let mut found_reason_event = false;
        for i in 0..events.len() {
            let (_, topics, data) = events.get(i).unwrap();
            if topics.len() != 1 {
                continue;
            }
            let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if topic != symbol_short!("Revoked") {
                continue;
            }
            let (_, event_hash, event_reason): (Address, BytesN<32>, u32) =
                data.try_into_val(&env).unwrap();
            if event_hash == reason_hash {
                assert_eq!(event_reason, RevocationReason::Superseded as u32);
                found_reason_event = true;
            }
        }
        assert!(found_reason_event);
    }

    #[test]
    fn test_get_active_vc_count_uses_cache_with_registry_configured() {
        // Acceptance criteria for #481:
        // configure revocation registry, anchor 3 VCs, revoke 1 via registry,
        // assert get_active_vc_count returns 2.
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);

        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let hash_a = BytesN::from_array(&env, &[0u8; 32]);
        let hash_b = BytesN::from_array(&env, &[1u8; 32]);
        let hash_c = BytesN::from_array(&env, &[2u8; 32]);
        identity.anchor_vc(&issuer, &subject, &hash_a);
        identity.anchor_vc(&issuer, &subject, &hash_b);
        identity.anchor_vc(&issuer, &subject, &hash_c);

        assert_eq!(identity.get_active_vc_count(&subject), 3);

        // Revoke exactly one of the VCs via the revocation registry. This flows
        // through mark_vc_revoked, which must decrement the ActiveVCCount cache.
        revocation.revoke(&issuer, &subject, &hash_a);

        assert_eq!(identity.get_active_vc_count(&subject), 2);

        // The cache must remain authoritative even when the registry stays linked.
        revocation.revoke(&issuer, &subject, &hash_b);
        assert_eq!(identity.get_active_vc_count(&subject), 1);
    }

    #[test]
    fn test_revoke_unknown_vc_rolls_back_registry_state() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);
        revocation.set_identity_oracle(&identity_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let unknown_hash = BytesN::from_array(&env, &[124u8; 32]);

        assert!(!revocation.is_revoked(&unknown_hash));
        assert!(
            revocation
                .try_revoke(&issuer, &subject, &unknown_hash)
                .is_err(),
            "identity-oracle must reject an unknown VC"
        );

        assert!(
            !revocation.is_revoked(&unknown_hash),
            "the failed identity-oracle callback must roll back registry state"
        );
        assert_eq!(revocation.get_revocation_count(&issuer), 0);
        assert_eq!(revocation.list_revoked(&issuer, &0, &10).len(), 0);
    }

    #[test]
    fn test_only_registered_issuer_can_revoke_vc_hash_integration() {
        let env = Env::default();
        env.mock_all_auths();

        // Setup: register and initialize all 3 contracts
        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let _identity = IdentityOracleClient::new(&env, &identity_id);
        let _credit = CreditOracleClient::new(&env, &credit_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        revocation.initialize(&admin);

        // Two different issuers
        let issuer_a = Address::generate(&env);
        let issuer_b = Address::generate(&env);
        let subject = Address::generate(&env);

        // A VC hash that issuer_b should not be able to revoke after issuer_a registered it
        let vc_hash = BytesN::from_array(&env, &[7u8; 32]);

        // First revoke by issuer_a registers the authority.
        revocation.revoke(&issuer_a, &subject, &vc_hash);
        assert!(revocation.is_revoked(&vc_hash));

        // Second revoke by issuer_b must fail.
        let res = revocation.try_revoke(&issuer_b, &subject, &vc_hash);
        assert_eq!(
            res,
            Err(Ok(
                revocation_registry::RevocationRegistryError::IssuerMismatch
            ))
        );
    }

    #[test]
    fn test_batch_revoke_integration() {
        let env = Env::default();
        env.mock_all_auths();

        // 1. Register and initialize all 3 contracts
        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        revocation.initialize(&admin);

        // 2. Register issuer
        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        // 3. Create subject and DID
        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmBatchTestDID");
        identity.anchor_did(&subject, &cid);

        // 4. Anchor 5 VCs for the subject
        let mut vc_hashes = soroban_sdk::Vec::new(&env);
        for i in 0..5u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            identity.anchor_vc(&issuer, &subject, &vc_hash);
            vc_hashes.push_back(vc_hash);
        }

        // 5. Assert is_verified is true (5 active VCs)
        assert!(identity.is_verified(&subject));

        // 6. Assert get_total_vc_count returns 5
        assert_eq!(identity.get_total_vc_count(&subject), 5);

        // 7. Create a vector of the first 3 hashes to batch revoke
        let mut batch_revoke_hashes = soroban_sdk::Vec::new(&env);
        for i in 0..3usize {
            batch_revoke_hashes.push_back(vc_hashes.get(i as u32).unwrap());
        }

        // 8. Batch revoke the 3 VCs on revocation-registry
        revocation.batch_revoke(&issuer, &batch_revoke_hashes);

        // 9. Assert is_revoked returns true for each of the 3 revoked hashes
        for i in 0..3usize {
            let revoked_hash = vc_hashes.get(i as u32).unwrap();
            assert!(
                revocation.is_revoked(&revoked_hash),
                "VC hash {} should be revoked",
                i
            );
        }

        // 10. Assert is_revoked returns false for the 2 non-revoked hashes
        for i in 3..5usize {
            let active_hash = vc_hashes.get(i as u32).unwrap();
            assert!(
                !revocation.is_revoked(&active_hash),
                "VC hash {} should not be revoked",
                i
            );
        }

        // 11. Mark the 3 VCs as revoked on identity-oracle
        for i in 0..3usize {
            let revoked_hash = vc_hashes.get(i as u32).unwrap();
            identity.mark_vc_revoked(&issuer, &subject, &revoked_hash);
        }

        // 12. Assert is_verified is still true (2 active VCs remain)
        assert!(
            identity.is_verified(&subject),
            "Subject should still be verified with 2 active VCs"
        );

        // 13. Assert get_total_vc_count returns 5 (total count unchanged after revocation)
        assert_eq!(
            identity.get_total_vc_count(&subject),
            5,
            "Total VC count should remain 5"
        );

        // 14. Setup credit-oracle to test score changes
        let lender = Address::generate(&env);
        let feeder = Address::generate(&env);
        credit.register_lender(&admin, &lender);
        credit.register_feeder(&admin, &feeder);

        // 15. Set initial VC count to 5 and compute score
        credit.set_vc_count(&feeder, &subject, &5);
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }
        let score_with_5_vcs = credit.compute_score(&subject);

        // 16. Update VC count to 2 (after batch revocation) and recompute score
        credit.set_vc_count(&feeder, &subject, &2);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let score_with_2_vcs = credit.compute_score(&subject);

        // 17. Assert score decreased due to fewer active VCs
        assert!(
            score_with_2_vcs < score_with_5_vcs,
            "Score with 2 VCs ({}) should be less than score with 5 VCs ({})",
            score_with_2_vcs,
            score_with_5_vcs
        );
    }

    #[test]
    fn test_cross_contract_score_not_inflated_after_revocation() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);

        // Anchor 3 VCs for the subject
        let vc_hashes: [BytesN<32>; 3] = [
            BytesN::from_array(&env, &[1u8; 32]),
            BytesN::from_array(&env, &[2u8; 32]),
            BytesN::from_array(&env, &[3u8; 32]),
        ];
        for vc_hash in &vc_hashes {
            identity.anchor_vc(&issuer, &subject, vc_hash);
        }

        // Configure credit-oracle to use cross-contract VC count lookup
        credit.set_identity_oracle(&admin, &identity_id);

        // Compute initial score (3 active VCs)
        let initial_score = credit.compute_score(&subject);
        assert!(
            initial_score > 300,
            "expected initial score > 300, got {}",
            initial_score
        );

        // Revoke 2 of the 3 VCs
        identity.mark_vc_revoked(&issuer, &subject, &vc_hashes[0]);
        identity.mark_vc_revoked(&issuer, &subject, &vc_hashes[1]);

        // Advance ledger to allow recomputation
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        // Compute new score (1 active VC)
        let score_after_revocation = credit.compute_score(&subject);

        // Verify score is lower after revocation (cross-contract path uses get_active_vc_count)
        assert!(
            score_after_revocation < initial_score,
            "expected score after revocation ({}) < initial score ({}) when using cross-contract lookup",
            score_after_revocation,
            initial_score
        );

        // Also verify get_active_vc_count returns correct count
        assert_eq!(identity.get_active_vc_count(&subject), 1);
        assert_eq!(identity.get_total_vc_count(&subject), 3);
    }

    #[test]
    fn test_batch_revoke_mixed_hashes_atomicity() {
        let env = Env::default();
        env.mock_all_auths();

        let revocation_id = env.register(RevocationRegistry, ());
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        revocation.initialize(&admin);

        let issuer1 = Address::generate(&env);
        let issuer2 = Address::generate(&env);
        let subject = Address::generate(&env);

        let hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let hash2 = BytesN::from_array(&env, &[2u8; 32]); // This will belong to issuer2
        let hash3 = BytesN::from_array(&env, &[3u8; 32]);

        // issuer2 revokes hash2 individually to claim authority
        revocation.revoke(&issuer2, &subject, &hash2);
        assert!(revocation.is_revoked(&hash2));

        // Create a batch with mixed hashes
        let mut batch = soroban_sdk::Vec::new(&env);
        batch.push_back(hash1.clone());
        batch.push_back(hash2.clone()); // belongs to issuer2
        batch.push_back(hash3.clone());

        // issuer1 attempts to batch revoke the hashes
        let res = revocation.try_batch_revoke(&issuer1, &batch);

        // Assert the call failed with IssuerMismatch
        assert_eq!(
            res,
            Err(Ok(
                revocation_registry::RevocationRegistryError::IssuerMismatch
            ))
        );

        // Verify that hash1 and hash3 were NOT revoked (atomicity check)
        assert!(!revocation.is_revoked(&hash1));
        assert!(!revocation.is_revoked(&hash3));
    }

    /// An oversized batch submitted without the issuer's authorization must
    /// fail with an auth error, not `BatchTooLarge`: `require_auth()` runs
    /// before the batch-size check so unauthenticated callers cannot probe
    /// validation logic without paying for authorization.
    #[test]
    fn test_batch_revoke_requires_auth_before_size_check() {
        let env = Env::default();
        // Deliberately do NOT mock authorizations: nothing is signed.
        let revocation_id = env.register(RevocationRegistry, ());
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let issuer = Address::generate(&env);

        // 101 hashes: exceeds the batch size limit.
        let mut batch = soroban_sdk::Vec::new(&env);
        for i in 0..101u32 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = (i % 256) as u8;
            hash_arr[1] = (i / 256) as u8;
            batch.push_back(BytesN::from_array(&env, &hash_arr));
        }

        let res = revocation.try_batch_revoke(&issuer, &batch);

        match res {
            // Host-level auth error: expected, authorization is enforced first.
            Err(Err(soroban_sdk::InvokeError::Abort)) => {}
            // A contract-level BatchTooLarge would mean the size check ran
            // before auth.
            Err(Ok(e)) => panic!(
                "expected auth error before size check, got contract error {:?}",
                e
            ),
            other => panic!(
                "unauthorized batch_revoke must fail with an auth error, got {:?}",
                other.map(|_| ())
            ),
        }
    }

    #[test]
    fn test_revocation_registry_count_and_list_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let revocation_id = env.register(RevocationRegistry, ());
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        revocation.initialize(&admin);

        let issuer1 = Address::generate(&env);
        let issuer2 = Address::generate(&env);

        assert_eq!(revocation.get_revocation_count(&issuer1), 0);
        assert_eq!(revocation.get_revocation_count(&issuer2), 0);
        assert_eq!(revocation.list_revoked(&issuer1, &0, &10).len(), 0);

        let subject = Address::generate(&env);
        // 1. Single revocation by issuer1
        let hash_a = BytesN::from_array(&env, &[101u8; 32]);
        revocation.revoke(&issuer1, &subject, &hash_a);

        assert_eq!(revocation.get_revocation_count(&issuer1), 1);
        let list1 = revocation.list_revoked(&issuer1, &0, &10);
        assert_eq!(list1.len(), 1);
        assert_eq!(list1.get(0).unwrap(), hash_a);

        // 2. Batch revocation by issuer1
        let hash_b = BytesN::from_array(&env, &[102u8; 32]);
        let hash_c = BytesN::from_array(&env, &[103u8; 32]);
        let mut batch = soroban_sdk::Vec::new(&env);
        batch.push_back(hash_b.clone());
        batch.push_back(hash_c.clone());
        revocation.batch_revoke(&issuer1, &batch);

        assert_eq!(revocation.get_revocation_count(&issuer1), 3);
        let list1_all = revocation.list_revoked(&issuer1, &0, &10);
        assert_eq!(list1_all.len(), 3);
        assert_eq!(list1_all.get(0).unwrap(), hash_a);
        assert_eq!(list1_all.get(1).unwrap(), hash_b);
        assert_eq!(list1_all.get(2).unwrap(), hash_c);

        // 3. Single revocation by issuer2
        let hash_d = BytesN::from_array(&env, &[104u8; 32]);
        revocation.revoke(&issuer2, &subject, &hash_d);

        assert_eq!(revocation.get_revocation_count(&issuer2), 1);
        assert_eq!(revocation.get_revocation_count(&issuer1), 3);
        let list2 = revocation.list_revoked(&issuer2, &0, &10);
        assert_eq!(list2.len(), 1);
        assert_eq!(list2.get(0).unwrap(), hash_d);
    }

    /// Issue #933: once the governance contract accepts the credit-oracle admin
    /// role through `accept_oracle_admin`, `credit-oracle.get_governance()`
    /// reports it (the reverse lookup of governance's stored credit-oracle).
    #[test]
    fn test_get_governance_reports_governance_after_accept_oracle_admin() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());
        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);
        assert_eq!(credit.get_governance(), None);

        credit.propose_new_admin(&gov_id);
        assert_eq!(
            credit.get_governance(),
            None,
            "proposing governance as admin must not record it yet"
        );

        gov.accept_oracle_admin();
        assert_eq!(credit.get_governance(), Some(gov_id.clone()));
        assert_eq!(credit.get_admin(), Some(gov_id));
    }

    /// Integration test: create a proposal, cancel it, then verify execute fails
    /// with ProposalAlreadyCancelled.
    ///
    /// Acceptance criteria for cancel_proposal:
    ///   - cancel_proposal(proposer, proposal_id) succeeds.
    ///   - Cancelled proposals cannot be executed.
    ///   - ProposalCancelled event is emitted.
    #[test]
    fn test_cancel_proposal_create_cancel_execute_fails() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        // Transfer oracle admin to governance contract
        credit.propose_new_admin(&gov_id);
        gov.accept_oracle_admin();

        let proposed_weights = ScoringWeights {
            vc_weight: 50,
            tx_weight: 20,
            repayment_weight: 30,
        };

        // Create a proposal
        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));

        // Cast a passing vote (so execute would succeed if not cancelled)
        let voter = Address::generate(&env);
        gov.register_voter(&admin, &voter, &200);
        gov.vote(&voter, &proposal_id, &true, &200);

        // Proposer cancels the proposal
        gov.cancel_proposal(&proposer, &proposal_id);

        // Capture events immediately after cancel_proposal, before any other call drains them.
        // env.events().all() is a draining operation - any subsequent client call will
        // clear the buffer, so we must read it before get_proposal.
        let events = env.events().all();

        // Verify the proposal is marked cancelled on-chain
        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(proposal.cancelled, "proposal must be marked cancelled");
        assert!(!proposal.executed, "proposal must not be executed");

        // Verify the PropCanc event was emitted
        let cancel_events: Vec<_> = events
            .iter()
            .filter(|(id, topics, _)| {
                if *id != gov_id || topics.len() != 2 {
                    return false;
                }
                let sym: Result<soroban_sdk::Symbol, _> = topics.get(0).unwrap().try_into_val(&env);
                sym.map(|s| s == soroban_sdk::symbol_short!("PropCanc"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(
            cancel_events.len(),
            1,
            "exactly one PropCanc event must be emitted"
        );
        let (_, topics, data) = &cancel_events[0];
        let event_proposal_id: u64 = topics.get(1).unwrap().try_into_val(&env).unwrap();
        assert_eq!(event_proposal_id, proposal_id);
        let event_canceller: soroban_sdk::Address = data.clone().try_into_val(&env).unwrap();
        assert_eq!(event_canceller, proposer);

        // Advance ledger past expiry and execution delay so execute would normally proceed
        env.ledger().with_mut(|l| {
            l.sequence_number += 101;
        });

        // Execute must fail with ProposalAlreadyCancelled
        let res = gov.try_execute(&proposal_id);
        assert_eq!(
            res,
            Err(Ok(GovernanceError::ProposalAlreadyCancelled)),
            "expected ProposalAlreadyCancelled when executing a cancelled proposal"
        );
    }

    /// Admin can also cancel a proposal (not just the proposer).
    #[test]
    fn test_admin_can_cancel_proposal() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        let proposed_weights = ScoringWeights {
            vc_weight: 40,
            tx_weight: 30,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));

        // Admin (not the proposer) cancels the proposal
        gov.cancel_proposal(&admin, &proposal_id);

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(
            proposal.cancelled,
            "admin should be able to cancel a proposal"
        );
    }

    /// The emergency guardian can veto a proposal that has already passed
    /// voting while it is still inside the execution-delay timelock. The veto
    /// is permanent and execution fails with `ProposalAlreadyCancelled`.
    #[test]
    fn test_emergency_veto_blocks_execution_during_timelock() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register_contract(None, Governance);

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        // Transfer oracle admin to governance contract.
        credit.propose_new_admin(&gov_id);
        gov.accept_oracle_admin();

        let guardian = Address::generate(&env);
        gov.set_guardian(&admin, &guardian);
        assert_eq!(gov.get_guardian(), Some(guardian.clone()));

        let proposed_weights = ScoringWeights {
            vc_weight: 50,
            tx_weight: 20,
            repayment_weight: 30,
        };
        let proposer = soroban_sdk::Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &50, &test_cid(&env));

        let voter = Address::generate(&env);
        gov.register_voter(&admin, &voter, &200);
        gov.vote(&voter, &proposal_id, &true, &200);

        // Voting has concluded but the execution timelock is still running.
        env.ledger().with_mut(|l| {
            l.sequence_number += 101;
        });
        assert_eq!(
            gov.try_execute(&proposal_id),
            Err(Ok(GovernanceError::TimelockNotExpired))
        );

        let reason = String::from_str(&env, "emergency: compromised proposer key");
        gov.emergency_veto(&guardian, &proposal_id, &reason);

        // Capture events before any further contract call drains the buffer.
        let events = env.events().all();
        let veto_events: Vec<_> = events
            .iter()
            .filter(|(id, topics, _)| {
                if *id != gov_id || topics.len() != 2 {
                    return false;
                }
                let sym: Result<Symbol, _> = topics.get(0).unwrap().try_into_val(&env);
                sym.map(|s| s == Symbol::new(&env, "ProposalVetoed"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(veto_events.len(), 1, "exactly one ProposalVetoed event");
        let (_, topics, data) = &veto_events[0];
        let event_proposal_id: u64 = topics.get(1).unwrap().try_into_val(&env).unwrap();
        assert_eq!(event_proposal_id, proposal_id);
        let (event_guardian, event_reason): (soroban_sdk::Address, String) =
            data.clone().try_into_val(&env).unwrap();
        assert_eq!(event_guardian, guardian);
        assert_eq!(event_reason, reason);

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(proposal.cancelled, "proposal must be cancelled by veto");
        assert!(!proposal.executed, "veto must not execute the proposal");
        assert_eq!(gov.get_veto_reason(&proposal_id), Some(reason));

        // Unexecutable immediately, still inside the timelock.
        assert_eq!(
            gov.try_execute(&proposal_id),
            Err(Ok(GovernanceError::ProposalAlreadyCancelled))
        );

        // Unexecutable after the delay period would have elapsed.
        env.ledger().with_mut(|l| {
            l.sequence_number += 50;
        });
        assert_eq!(
            gov.try_execute(&proposal_id),
            Err(Ok(GovernanceError::ProposalAlreadyCancelled))
        );
    }

    /// A third party (neither proposer nor admin) cannot cancel a proposal.
    #[test]
    fn test_unauthorized_cancel_is_rejected() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        let proposed_weights = ScoringWeights {
            vc_weight: 40,
            tx_weight: 30,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));

        let third_party = Address::generate(&env);
        let res = gov.try_cancel_proposal(&third_party, &proposal_id);
        assert_eq!(
            res,
            Err(Ok(GovernanceError::NotAuthorized)),
            "third party must not be able to cancel a proposal"
        );

        // Proposal must remain active
        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(!proposal.cancelled, "proposal must not be cancelled");
    }

    /// Cancelling an already-cancelled proposal returns ProposalAlreadyCancelled.
    #[test]
    fn test_double_cancel_is_rejected() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        let proposed_weights = ScoringWeights {
            vc_weight: 40,
            tx_weight: 30,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));

        // First cancel succeeds
        gov.cancel_proposal(&proposer, &proposal_id);

        // Second cancel must fail
        let res = gov.try_cancel_proposal(&proposer, &proposal_id);
        assert_eq!(
            res,
            Err(Ok(GovernanceError::ProposalAlreadyCancelled)),
            "second cancel must return ProposalAlreadyCancelled"
        );
    }

    /// Voting on a cancelled proposal must be rejected with
    /// ProposalAlreadyCancelled, even while the voting period is still open.
    /// Execution of the cancelled proposal must also remain rejected.
    #[test]
    fn test_vote_after_cancel_is_rejected() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        let proposed_weights = ScoringWeights {
            vc_weight: 40,
            tx_weight: 30,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));

        // Register a voter and cast a vote before cancellation.
        let voter1 = Address::generate(&env);
        let voter2 = Address::generate(&env);
        gov.register_voter(&admin, &voter1, &500);
        gov.register_voter(&admin, &voter2, &500);
        gov.vote(&voter1, &proposal_id, &true, &300);

        // Proposer cancels while voting is still open.
        gov.cancel_proposal(&proposer, &proposal_id);

        // New votes must be rejected even though the voting period has not
        // expired.
        let res = gov.try_vote(&voter2, &proposal_id, &true, &100);
        assert_eq!(
            res,
            Err(Ok(GovernanceError::ProposalAlreadyCancelled)),
            "vote after cancel must return ProposalAlreadyCancelled"
        );

        // Votes cast before cancellation are preserved for audit.
        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(proposal.cancelled, "proposal must be marked cancelled");
        assert_eq!(
            proposal.votes_for, 300,
            "pre-cancel votes must be preserved"
        );

        // Advance past the voting period: execution stays rejected.
        env.ledger().with_mut(|l| {
            l.sequence_number += 101;
        });
        let res = gov.try_execute(&proposal_id);
        assert_eq!(
            res,
            Err(Ok(GovernanceError::ProposalAlreadyCancelled)),
            "executing a cancelled proposal must return ProposalAlreadyCancelled"
        );
    }

    /// An executed governance proposal cannot be cancelled while its queued
    /// credit-oracle weights are waiting for the oracle timelock.
    #[test]
    fn test_cancel_executed_proposal_preserves_pending_oracle_weights() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        credit.propose_new_admin(&gov_id);
        gov.accept_oracle_admin();

        let proposed_weights = ScoringWeights {
            vc_weight: 50,
            tx_weight: 20,
            repayment_weight: 30,
        };
        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));

        let voter = Address::generate(&env);
        gov.register_voter(&admin, &voter, &200);
        gov.vote(&voter, &proposal_id, &true, &200);

        env.ledger().with_mut(|ledger| {
            ledger.sequence_number += 101;
        });
        gov.execute(&proposal_id);

        let cancel_result = gov.try_cancel_proposal(&proposer, &proposal_id);
        assert_eq!(
            cancel_result,
            Err(Ok(GovernanceError::ProposalAlreadyExecuted))
        );

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(proposal.executed);
        assert!(!proposal.cancelled);

        let active_weights = credit.get_scoring_weights();
        assert_eq!(active_weights.vc_weight, 40);
        assert_eq!(active_weights.tx_weight, 30);
        assert_eq!(active_weights.repayment_weight, 30);

        let pending = credit.get_pending_weights().unwrap();
        assert_eq!(pending.weights.vc_weight, proposed_weights.vc_weight);
        assert_eq!(pending.weights.tx_weight, proposed_weights.tx_weight);
        assert_eq!(
            pending.weights.repayment_weight,
            proposed_weights.repayment_weight
        );
        assert!(
            pending.effective_ledger > env.ledger().sequence(),
            "the oracle timelock must not have expired"
        );
    }

    /// Integration test for governance execution timelock:
    /// vote passes  advance past voting  execution rejected (timelock)
    /// advance past delay  execution succeeds.
    ///
    /// This follows the double-timelock model from docs/governance.md 2.2:
    /// `execute()` only queues weights in the credit-oracle via
    /// `propose_weights()` (starting the fixed 17,280-ledger timelock); the
    /// weights do NOT become active until `apply_weights()` is called after
    /// that timelock expires. This test therefore:
    ///   1. execute()  active weights unchanged (still default)
    ///   2. advance 17,282 ledgers and bump instance TTL on both contracts
    ///   3. apply_weights()
    ///   4. verify active weights now equal the proposal's values.
    #[test]
    fn test_governance_execution_timelock_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);
        credit.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        // Transfer oracle admin to governance contract
        credit.propose_new_admin(&gov_id);
        gov.accept_oracle_admin();

        let proposed_weights = ScoringWeights {
            vc_weight: 50,
            tx_weight: 20,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        // voting_period = 100 ledgers, execution_delay = 50 ledgers
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &50, &test_cid(&env));

        // Cast passing votes
        let voter = Address::generate(&env);

        // Register voter with sufficient weight
        gov.register_voter(&admin, &voter, &200);

        gov.vote(&voter, &proposal_id, &true, &200);

        // Step 1: advance just past voting period (expiry_ledger + 1)
        // but still within the execution timelock window
        env.ledger().with_mut(|l| {
            l.sequence_number += 101;
        });

        // Execution must fail - timelock not yet expired
        let res = gov.try_execute(&proposal_id);
        assert_eq!(
            res,
            Err(Ok(GovernanceError::TimelockNotExpired)),
            "expected TimelockNotExpired while within execution delay window"
        );

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(!proposal.executed, "proposal must not be executed yet");

        // Step 2: advance past the execution timelock (50 more ledgers)
        env.ledger().with_mut(|l| {
            l.sequence_number += 50;
        });

        // Execution must now succeed
        gov.execute(&proposal_id);

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(
            proposal.executed,
            "proposal must be executed after timelock"
        );

        // Verify weights are NOT changed immediately (timelock in effect)
        let weights_after_execute = credit.get_scoring_weights();
        assert_eq!(weights_after_execute.vc_weight, 40); // Still default

        // Advance ledger past timelock (~24 hours = 17,280 ledgers)
        let jump = 17_280 + 2;
        env.as_contract(&credit_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&gov_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.ledger().with_mut(|l| {
            l.sequence_number += jump;
        });

        // Apply weights after timelock
        gov.apply_weights();

        // Verify weights were applied to the credit oracle
        let weights = credit.get_scoring_weights();
        assert_eq!(weights.vc_weight, 50);
        assert_eq!(weights.tx_weight, 20);
        assert_eq!(weights.repayment_weight, 30);
    }

    #[test]
    fn test_governance_integration_deploy_all_contracts_and_admin_flow() {
        let env = Env::default();
        env.mock_all_auths();

        // Deploy all four contracts
        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let gov_id = env.register(Governance, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);

        // Initialize all contracts with the same admin for simplicity
        identity.initialize(&admin);
        credit.initialize(&admin);
        revocation.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100);

        // Wire identity <-> revocation and credit <-> identity
        identity.set_revocation_registry(&revocation_id);
        credit.set_identity_oracle(&admin, &identity_id);

        // 1) Two-step admin transfer on `credit`: admin -> new_admin
        let new_admin = Address::generate(&env);
        // Propose new admin (signed by current admin)
        credit.propose_new_admin(&new_admin);
        // Accept as new admin
        credit.accept_admin(&new_admin);

        // Verify admin changed by exercising an admin-only call using `new_admin`
        let feeder = Address::generate(&env);
        credit.register_feeder(&new_admin, &feeder);

        // 2) Transfer oracle admin to governance contract
        credit.propose_new_admin(&gov_id);
        // Governance accepts the oracle admin on its behalf
        gov.accept_oracle_admin();

        // 3) Governance proposal lifecycle: create -> vote -> execute -> apply
        let proposed_weights = ScoringWeights {
            vc_weight: 45,
            tx_weight: 25,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &10u32, &0u32, &test_cid(&env));

        // Cast votes to pass the proposal
        let voter = Address::generate(&env);

        // Register voter with sufficient weight
        gov.register_voter(&admin, &voter, &200i128);

        gov.vote(&voter, &proposal_id, &true, &200i128);

        // Advance ledger past voting expiry
        env.ledger().with_mut(|l| {
            l.sequence_number += 11;
        });

        // Execute proposal (governance is now credit admin and will propose weights)
        gov.execute(&proposal_id);

        // Advance ledger to pass credit-oracle timelock and apply the proposed weights
        let jump = 100_000u32;
        env.as_contract(&credit_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.ledger().with_mut(|l| {
            l.sequence_number += jump;
        });

        credit.apply_weights();

        // Verify the credit oracle weights were updated
        let active_weights = credit.get_scoring_weights();
        assert_eq!(active_weights.vc_weight, 45);
        assert_eq!(active_weights.tx_weight, 25);
        assert_eq!(active_weights.repayment_weight, 30);
    }

    #[test]
    fn test_list_issuers_reflects_register_and_deregister_operations() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);

        let issuer_a = Address::generate(&env);
        let issuer_b = Address::generate(&env);
        let issuer_c = Address::generate(&env);

        identity.register_issuer(&issuer_a);
        identity.register_issuer(&issuer_b);
        identity.register_issuer(&issuer_c);

        let all = identity.list_issuers();
        assert_eq!(all.len(), 3);

        identity.deregister_issuer(&issuer_b);
        let after = identity.list_issuers();
        assert_eq!(after.len(), 2);
        // remaining entries should be a and c in some order
        let mut found_a = false;
        let mut found_c = false;
        for i in 0..after.len() {
            let a = after.get(i).unwrap();
            if a == issuer_a {
                found_a = true;
            }
            if a == issuer_c {
                found_c = true;
            }
        }
        assert!(
            found_a && found_c,
            "expected issuer_a and issuer_c to remain"
        );
    }

    #[test]
    fn test_reregistering_deregistered_issuer_does_not_duplicate_index() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);

        let issuer = Address::generate(&env);

        identity.register_issuer(&issuer);
        let first = identity.list_issuers();
        assert_eq!(first.len(), 1);

        identity.deregister_issuer(&issuer);
        let after_dereg = identity.list_issuers();
        assert_eq!(after_dereg.len(), 0);

        // Re-register - should not create a duplicate entry in the compacted index
        identity.register_issuer(&issuer);
        let after_rereg = identity.list_issuers();
        assert_eq!(after_rereg.len(), 1);
    }

    #[test]
    fn test_get_issuers_paginated_and_count_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);

        assert_eq!(identity.get_issuer_count(), 0);
        assert_eq!(identity.get_issuers_paginated(&0, &10).len(), 0);
        assert_eq!(identity.get_issuers_paginated(&5, &10).len(), 0);

        let mut issuers = std::vec::Vec::new();
        for _ in 0..5 {
            let iss = Address::generate(&env);
            identity.register_issuer(&iss);
            issuers.push(iss);
        }

        assert_eq!(identity.get_issuer_count(), 5);

        // Sub-slice pagination
        let page1 = identity.get_issuers_paginated(&0, &2);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1.get(0).unwrap(), issuers[0]);
        assert_eq!(page1.get(1).unwrap(), issuers[1]);

        let page2 = identity.get_issuers_paginated(&2, &2);
        assert_eq!(page2.len(), 2);
        assert_eq!(page2.get(0).unwrap(), issuers[2]);
        assert_eq!(page2.get(1).unwrap(), issuers[3]);

        let page3 = identity.get_issuers_paginated(&4, &2);
        assert_eq!(page3.len(), 1);
        assert_eq!(page3.get(0).unwrap(), issuers[4]);

        // Beyond array length returns empty Vec
        let empty_page = identity.get_issuers_paginated(&10, &10);
        assert_eq!(empty_page.len(), 0);
    }

    #[test]
    fn test_protocol_stats_identity_oracle_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        // Verify initial stats are zero
        let stats0 = identity.get_protocol_stats();
        assert_eq!(stats0.total_dids_anchored, 0);
        assert_eq!(stats0.total_vcs_anchored, 0);
        assert_eq!(stats0.total_vcs_revoked, 0);

        // Anchor a DID
        let subject = Address::generate(&env);
        let cid = soroban_sdk::String::from_str(&env, "ipfs://QmStatsTestDID");
        identity.anchor_did(&subject, &cid);

        let stats1 = identity.get_protocol_stats();
        assert_eq!(stats1.total_dids_anchored, 1);

        // Anchor two VCs
        let vc_hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash1);
        identity.anchor_vc(&issuer, &subject, &vc_hash2);

        let stats2 = identity.get_protocol_stats();
        assert_eq!(stats2.total_vcs_anchored, 2);
        assert_eq!(stats2.total_vcs_revoked, 0);

        // Revoke one VC
        identity.mark_vc_revoked(&issuer, &subject, &vc_hash1);

        let stats3 = identity.get_protocol_stats();
        assert_eq!(stats3.total_vcs_anchored, 2);
        assert_eq!(stats3.total_vcs_revoked, 1);
    }

    #[test]
    fn test_protocol_stats_credit_oracle_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        credit.initialize(&admin);
        credit.register_lender(&admin, &lender);

        // Verify initial stats are zero
        let stats0 = credit.get_protocol_stats();
        assert_eq!(stats0.total_subjects_scored, 0);
        assert_eq!(stats0.total_repayments_recorded, 0);

        // Record some repayments
        let subject = Address::generate(&env);
        for _ in 0..3 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }

        let stats1 = credit.get_protocol_stats();
        assert_eq!(stats1.total_repayments_recorded, 3);
        assert_eq!(stats1.total_subjects_scored, 0);

        // Compute score for the subject
        credit.compute_score(&subject);

        let stats2 = credit.get_protocol_stats();
        assert_eq!(stats2.total_subjects_scored, 1);

        // Advance ledger to bypass cooldown
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        // Compute score again for same subject - should NOT double count
        credit.compute_score(&subject);
        let stats3 = credit.get_protocol_stats();
        assert_eq!(stats3.total_subjects_scored, 1);

        // Compute score for a different subject
        let subject2 = Address::generate(&env);
        credit.compute_score(&subject2);

        let stats4 = credit.get_protocol_stats();
        assert_eq!(stats4.total_subjects_scored, 2);
    }

    #[test]
    fn test_protocol_metrics_credit_oracle_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        // Verify initial live metrics are all zero
        let m0: ProtocolMetrics = credit.get_protocol_metrics();
        assert_eq!(m0.total_volume_scored, 0);
        assert_eq!(m0.total_borrowers, 0);
        assert_eq!(m0.total_repayments_count, 0);

        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        // Record repayments
        credit.record_repayment(&lender, &subject1, &100_000_000i128, &true);
        credit.record_repayment(&lender, &subject1, &200_000_000i128, &false);
        let m_repay = credit.get_protocol_metrics();
        assert_eq!(m_repay.total_repayments_count, 2);
        assert_eq!(m_repay.total_borrowers, 0);
        assert_eq!(m_repay.total_volume_scored, 0);

        // Provide tx volume for both borrowers
        credit.update_tx_stats(
            &feeder,
            &subject1,
            &TxStats {
                volume_30d: 500_000_000,
                tx_count_30d: 10,
                avg_counterparties: 4,
            },
        );
        credit.update_tx_stats(
            &feeder,
            &subject2,
            &TxStats {
                volume_30d: 800_000_000,
                tx_count_30d: 20,
                avg_counterparties: 6,
            },
        );

        // First scoring for subject1
        credit.compute_score(&subject1);
        let m1 = credit.get_protocol_metrics();
        assert_eq!(m1.total_borrowers, 1);
        assert_eq!(m1.total_volume_scored, 500_000_000);
        assert_eq!(m1.total_repayments_count, 2);

        // Re-scoring subject1 after cooldown: strictly idempotent
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        credit.compute_score(&subject1);
        let m1_rescore = credit.get_protocol_metrics();
        assert_eq!(m1_rescore.total_borrowers, 1);
        assert_eq!(m1_rescore.total_volume_scored, 500_000_000);
        assert_eq!(m1_rescore.total_repayments_count, 2);

        // First scoring for subject2: accumulative
        credit.compute_score(&subject2);
        let m2 = credit.get_protocol_metrics();
        assert_eq!(m2.total_borrowers, 2);
        assert_eq!(m2.total_volume_scored, 1_300_000_000);
        assert_eq!(m2.total_repayments_count, 2);

        // Record a repayment for subject2
        credit.record_repayment(&lender, &subject2, &50_000_000i128, &true);
        let m_final = credit.get_protocol_metrics();
        assert_eq!(m_final.total_borrowers, 2);
        assert_eq!(m_final.total_volume_scored, 1_300_000_000);
        assert_eq!(m_final.total_repayments_count, 3);
    }

    /// Verify that deactivate/reactivate lifecycle works across identity-oracle
    /// and credit-oracle, and that compute_score returns 300 for deactivated subjects.
    #[test]
    fn test_deactivate_identity_affects_compute_score() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);

        // Link credit-oracle to identity-oracle for cross-contract lookups
        credit.set_identity_oracle(&admin, &identity_id);

        // Register an issuer
        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        // Create a subject with a DID and 2 VCs
        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDID");
        identity.anchor_did(&subject, &cid);

        let vc_hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash1);
        identity.anchor_vc(&issuer, &subject, &vc_hash2);

        // Register a lender and record repayments so score > 300
        let lender = Address::generate(&env);
        let feeder = Address::generate(&env);
        credit.register_lender(&admin, &lender);
        credit.register_feeder(&admin, &feeder);

        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }

        // 1. Initial score should be > 300 (has active VCs)
        let initial_score = credit.compute_score(&subject);
        assert!(
            initial_score > 300,
            "expected initial score > 300, got {}",
            initial_score
        );

        // 2. Deactivate the identity
        let revoked = identity.deactivate_identity(&subject);
        assert_eq!(revoked, 2);
        assert!(identity.is_deactivated(&subject));
        assert!(!identity.is_verified(&subject));
        // Advance ledger to satisfy compute_score cooldown
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        // 3. compute_score should now return 300 for deactivated subject
        let score_after_deactivation = credit.compute_score(&subject);
        assert_eq!(
            score_after_deactivation, 300,
            "expected score 300 for deactivated subject, got {}",
            score_after_deactivation
        );

        // 4. Reactivate the identity
        identity.reactivate_identity(&subject);
        assert!(!identity.is_deactivated(&subject));

        // 5. is_verified still false because VCs remain revoked
        assert!(!identity.is_verified(&subject));
        assert_eq!(identity.get_active_vc_count(&subject), 0);

        // 6. compute_score after reactivation is < initial but >= 300
        //    because repayment history and tx stats remain in the credit-oracle
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let score_after_reactivation = credit.compute_score(&subject);
        assert!(
            score_after_reactivation >= 300,
            "expected score >= 300 after reactivation, got {}",
            score_after_reactivation
        );
        assert!(
            score_after_reactivation < initial_score,
            "expected score after reactivation ({}) < initial score ({}), got {} (VCs are 0 but repayment data remains)",
            score_after_reactivation,
            initial_score,
            score_after_reactivation
        );

        // 7. Anchor a new VC - subject becomes verified again
        let vc_hash3 = BytesN::from_array(&env, &[3u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash3);
        assert!(identity.is_verified(&subject));
        assert_eq!(identity.get_active_vc_count(&subject), 1);

        // 8. Score should now be > 300 again
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let score_final = credit.compute_score(&subject);
        assert!(
            score_final > 300,
            "expected score > 300 after new VC, got {}",
            score_final
        );
    }

    /// Verify that computing a score twice captures the previous score in the record.
    #[test]
    fn test_score_record_preserves_previous_score() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        // First computation: base score with no data
        let first_score = credit.compute_score(&subject);
        assert_eq!(first_score, 300);

        // Verify previous_score is None on first write
        let record1 = credit.get_score(&subject).unwrap();
        assert_eq!(record1.previous_score, None);

        // Now add some data so the second computation yields a different score
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );
        credit.set_vc_count(&feeder, &subject, &1);
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }

        // Advance ledger so the new write is not skipped as unchanged
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        // Second computation
        let second_score = credit.compute_score(&subject);
        assert!(second_score > first_score);

        // Verify previous_score is set to the first score
        let record2 = credit.get_score(&subject).unwrap();
        assert_eq!(record2.previous_score, Some(first_score));
        assert_eq!(record2.score, second_score);
    }

    #[contract]
    pub struct CreditOracleV1Mock;

    #[contractimpl]
    impl CreditOracleV1Mock {
        pub fn initialize(env: Env, admin: soroban_sdk::Address) {
            env.storage().instance().set(&DataKey::Admin, &admin);
            let default_weights = ScoringWeights {
                vc_weight: 40,
                tx_weight: 30,
                repayment_weight: 30,
            };
            env.storage()
                .instance()
                .set(&DataKey::Config, &default_weights);
            env.storage()
                .instance()
                .set(&DataKey::ComputeCooldownLedgers, &1u32);
        }

        pub fn register_lender(env: Env, lender: soroban_sdk::Address) {
            env.storage()
                .persistent()
                .set(&DataKey::TrustedLender(lender), &true);
        }

        pub fn record_repayment(
            env: Env,
            _lender: soroban_sdk::Address,
            subject: soroban_sdk::Address,
            on_time: bool,
        ) {
            let mut record = env
                .storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject.clone()))
                .unwrap_or(RepaymentRecordV1 {
                    on_time_count: 0,
                    total_count: 0,
                });
            if on_time {
                record.on_time_count += 1;
            }
            record.total_count += 1;
            env.storage()
                .persistent()
                .set(&DataKey::RepaymentRecord(subject), &record);
        }
    }

    #[test]
    fn test_storage_migration_flow() {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register(CreditOracleV1Mock, ());
        let client_v1 = CreditOracleV1MockClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client_v1.initialize(&admin);

        let lender = Address::generate(&env);
        client_v1.register_lender(&lender);

        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        client_v1.record_repayment(&lender, &subject1, &true);
        client_v1.record_repayment(&lender, &subject1, &false);
        client_v1.record_repayment(&lender, &subject2, &true);

        let rec1_v1: RepaymentRecordV1 = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject1.clone()))
                .unwrap()
        });
        assert_eq!(rec1_v1.on_time_count, 1);
        assert_eq!(rec1_v1.total_count, 2);

        env.register_at(&contract_id, CreditOracle, ());
        let client_v2 = CreditOracleClient::new(&env, &contract_id);

        let score1_before = client_v2.compute_score(&subject1);
        assert!(score1_before > 300);

        client_v2.record_repayment(&lender, &subject1, &1000i128, &true);
        let rec1_v1_updated: RepaymentRecordV1 = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject1.clone()))
                .unwrap()
        });
        assert_eq!(rec1_v1_updated.on_time_count, 2);
        assert_eq!(rec1_v1_updated.total_count, 3);

        let mut subjects = soroban_sdk::Vec::new(&env);
        subjects.push_back(subject1.clone());
        subjects.push_back(subject2.clone());
        client_v2.migrate(&subjects);

        let rec1_v2: RepaymentRecord = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject1.clone()))
                .unwrap()
        });
        assert_eq!(rec1_v2.on_time_count, 2);
        assert_eq!(rec1_v2.total_count, 3);
        assert_eq!(rec1_v2.total_repaid, 0);

        client_v2.record_repayment(&lender, &subject1, &5000i128, &true);
        let rec1_v2_updated: RepaymentRecord = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject1.clone()))
                .unwrap()
        });
        assert_eq!(rec1_v2_updated.on_time_count, 3);
        assert_eq!(rec1_v2_updated.total_count, 4);
        assert_eq!(rec1_v2_updated.total_repaid, 5000);
    }

    /// Issue #932: identity-oracle's `get_vc_details` and the credit-oracle's
    /// cross-contract decode share one type, `IdentityVCRecord`.
    ///
    /// The second half decodes the call exactly the way `compute_score` does
    /// (`invoke_contract::<Vec<IdentityVCRecord>>`), and both halves must see only
    /// the active (non-revoked) records with every field intact.
    #[test]
    fn test_get_vc_details_decodes_as_shared_identity_vc_record() {
        use soroban_sdk::IntoVal as _;

        let env = Env::default();
        env.mock_all_auths();
        env.ledger().set_timestamp(1_700_000_000);

        let identity_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);

        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        identity.initialize(&admin);
        identity.register_issuer(&issuer);

        let hash_a = BytesN::from_array(&env, &[1u8; 32]);
        let hash_b = BytesN::from_array(&env, &[2u8; 32]);
        identity.anchor_vc(&issuer, &subject, &hash_a);
        env.ledger().set_timestamp(1_700_000_500);
        identity.anchor_vc(&issuer, &subject, &hash_b);

        // Typed client return value.
        let details = identity.get_vc_details(&subject);
        assert_eq!(details.len(), 2);
        let first = details.get(0).unwrap();
        let second = details.get(1).unwrap();
        assert_eq!(first.vc_hash, hash_a);
        assert_eq!(first.issuer, issuer);
        assert_eq!(first.anchored_at, 1_700_000_000);
        assert!(!first.revoked);
        assert_eq!(second.vc_hash, hash_b);
        assert_eq!(second.anchored_at, 1_700_000_500);

        // Decode as the credit-oracle does; it must be the same shared type.
        let decoded = env.invoke_contract::<soroban_sdk::Vec<credit_oracle::IdentityVCRecord>>(
            &identity_id,
            &Symbol::new(&env, "get_vc_details"),
            soroban_sdk::vec![&env, subject.clone().into_val(&env)],
        );
        assert_eq!(decoded.len(), 2);
        let decoded_first: credit_oracle::IdentityVCRecord = decoded.get(0).unwrap();
        assert_eq!(decoded_first.vc_hash, hash_a);
        assert_eq!(decoded_first.anchored_at, 1_700_000_000);

        // Revoked records drop out of both views.
        identity.mark_vc_revoked(&issuer, &subject, &hash_a);
        let remaining = identity.get_vc_details(&subject);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining.get(0).unwrap().vc_hash, hash_b);
    }

    #[test]
    fn test_identity_oracle_migration_flow() {
        let env = Env::default();
        env.mock_all_auths();

        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let did_uri =
            String::from_str(&env, "ipfs://QmTestDIDDocumentHash123456789012345678901234");

        let mut hash_bytes = [0u8; 32];
        hash_bytes[0] = 42;
        let vc_hash = BytesN::from_array(&env, &hash_bytes);
        let vc_record = identity_oracle::IdentityVCRecord {
            vc_hash: vc_hash.clone(),
            issuer: issuer.clone(),
            anchored_at: env.ledger().timestamp(),
            revoked: false,
        };

        // Simulate a V1 deployment by manually writing storage entries without StorageVersion.
        env.as_contract(&contract_id, || {
            // Instance storage: Admin set, StorageVersion NOT set (simulating V1)
            env.storage()
                .instance()
                .set(&identity_oracle::DataKey::Admin, &admin);
            assert!(!env
                .storage()
                .instance()
                .has(&identity_oracle::DataKey::StorageVersion));

            // Persistent storage: simulate pre-migration identity records
            env.storage().persistent().set(
                &identity_oracle::DataKey::TrustedIssuer(issuer.clone()),
                &true,
            );
            let mut issuers = soroban_sdk::Vec::new(&env);
            issuers.push_back(issuer.clone());
            env.storage()
                .persistent()
                .set(&identity_oracle::DataKey::IssuersIndex, &issuers);
            env.storage().persistent().set(
                &identity_oracle::DataKey::DIDDocument(subject.clone()),
                &did_uri,
            );

            let mut vcs = soroban_sdk::Vec::new(&env);
            vcs.push_back(vc_record);
            env.storage()
                .persistent()
                .set(&identity_oracle::DataKey::VCAnchors(subject.clone()), &vcs);
            env.storage().persistent().set(
                &identity_oracle::DataKey::ActiveVCCount(subject.clone()),
                &1u32,
            );
        });

        // Verify StorageVersion is absent before migration
        let version_before: Option<u32> = env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .get(&identity_oracle::DataKey::StorageVersion)
        });
        assert_eq!(version_before, None);

        // Verify pre-migration state is readable
        let issuers_before = client.list_issuers();
        assert_eq!(issuers_before.len(), 1);
        assert_eq!(issuers_before.get(0).unwrap(), issuer);
        assert_eq!(client.has_anchored_did(&subject), true);
        assert_eq!(client.get_did_document(&subject), Some(did_uri.clone()));
        assert_eq!(client.is_verified(&subject), true);
        assert_eq!(client.get_active_vc_count(&subject), 1);
        assert_eq!(client.get_vc_count(&subject), 1);
        assert_eq!(client.verify_vc(&subject, &vc_hash), true);

        // Execute migration
        client.migrate();

        // Verify StorageVersion is now set to 2
        let version_after: Option<u32> = env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .get(&identity_oracle::DataKey::StorageVersion)
        });
        assert_eq!(version_after, Some(2u32));

        // Verify reads still work properly after migration
        let issuers_list = client.list_issuers();
        assert_eq!(issuers_list.len(), 1);
        assert_eq!(issuers_list.get(0).unwrap(), issuer);
        assert_eq!(client.has_anchored_did(&subject), true);
        assert_eq!(client.get_did_document(&subject), Some(did_uri));
        assert_eq!(client.is_verified(&subject), true);
        assert_eq!(client.get_active_vc_count(&subject), 1);
        assert_eq!(client.get_vc_count(&subject), 1);
        assert_eq!(client.verify_vc(&subject, &vc_hash), true);
        let vc_records = client.get_vc_details(&subject);
        assert_eq!(vc_records.len(), 1);
        assert_eq!(vc_records.get(0).unwrap().vc_hash, vc_hash);

        // Verify new operations continue to succeed after migration
        let subject2 = Address::generate(&env);
        let did_uri2 = String::from_str(&env, "ipfs://QmSecondSubjectDIDDocumentHash123456789012");
        client.anchor_did(&subject2, &did_uri2);
        assert_eq!(client.get_did_document(&subject2), Some(did_uri2));

        // Verify migrate is idempotent
        client.migrate();
        let version_idempotent: Option<u32> = env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .get(&identity_oracle::DataKey::StorageVersion)
        });
        assert_eq!(version_idempotent, Some(2u32));
    }

    // -- Compute-score cooldown tests --------------------------------------

    /// cooldown = 1 (default): second call within the same ledger is rejected.
    #[test]
    fn test_compute_score_cooldown_rejects_same_ledger() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        // First call succeeds
        credit.compute_score(&subject);

        // Second call in the same ledger is rejected by cooldown
        let result = credit.try_compute_score(&subject);
        assert_eq!(
            result,
            Err(Ok(credit_oracle::CreditOracleError::ComputeCooldownActive))
        );
    }

    /// Deploy credit-oracle alongside identity-oracle, then verify the default
    /// compute cooldown blocks a rapid re-computation and allows it once the
    /// ledger advances past the cooldown window.
    #[test]
    fn test_compute_score_cooldown_with_identity_oracle() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmCooldownTestDID");
        identity.anchor_did(&subject, &cid);
        let vc_hash = BytesN::from_array(&env, &[42u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        // Deploy credit-oracle with identity-oracle as its live data source.
        credit.set_identity_oracle(&admin, &identity_id);
        assert_eq!(credit.get_compute_cooldown_ledgers(), 1);

        let first_score = credit.compute_score(&subject);
        let first_ledger = env.ledger().sequence();
        let record = credit.get_score(&subject).unwrap();
        assert_eq!(record.computed_at_ledger, first_ledger);

        // Recomputing in the same ledger must fail with ComputeCooldownActive.
        let result = credit.try_compute_score(&subject);
        assert_eq!(
            result,
            Err(Ok(CreditOracleError::ComputeCooldownActive)),
            "expected ComputeCooldownActive while cooldown is active"
        );

        // Advance one ledger past the cooldown window (default 1 ledger).
        env.ledger().set_sequence_number(first_ledger + 1);

        // Recomputation now succeeds and returns the same score for unchanged inputs.
        let second_score = credit.compute_score(&subject);
        assert_eq!(
            second_score, first_score,
            "expected recomputation to succeed with unchanged inputs"
        );
    }

    /// cooldown = 0: two compute_score calls within the same ledger both succeed.
    #[test]
    fn test_compute_score_no_cooldown_allows_same_ledger() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        // Override cooldown to 0
        env.as_contract(&credit_id, || {
            env.storage()
                .instance()
                .set(&DataKey::ComputeCooldownLedgers, &0u32);
        });

        let score1 = credit.compute_score(&subject);
        let score2 = credit.compute_score(&subject);

        // Both calls succeed and return identical scores (no input changed)
        assert_eq!(score1, score2);
    }

    /// Verify computed_at_ledger is updated after every successful write.
    #[test]
    fn test_compute_score_updates_last_computed_ledger() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        // First computation
        credit.compute_score(&subject);
        let record1 = credit.get_score(&subject).unwrap();
        assert_eq!(
            record1.computed_at_ledger,
            env.ledger().sequence(),
            "first computed_at_ledger should match current ledger"
        );

        // Advance ledger and change an input so a write actually occurs
        let feeder = Address::generate(&env);
        credit.register_feeder(&admin, &feeder);
        credit.set_vc_count(&feeder, &subject, &3);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        // Second computation - write occurs because VC count changed
        credit.compute_score(&subject);
        let record2 = credit.get_score(&subject).unwrap();
        assert_eq!(
            record2.computed_at_ledger,
            env.ledger().sequence(),
            "second computed_at_ledger should match updated ledger"
        );
        assert!(
            record2.computed_at_ledger > record1.computed_at_ledger,
            "computed_at_ledger should increase after recomputation"
        );
    }

    /// A cached score must be reported stale once the current ledger is more
    /// than `STALE_LEDGER_AGE` (~30 days / 86_400 ledgers) ahead of the ledger
    /// it was computed at.
    #[test]
    fn test_get_score_stale_by_ledger_age() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register_contract(None, IdentityOracle);
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        credit.set_identity_oracle(&admin, &identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        identity.anchor_did(&subject, &String::from_str(&env, "ipfs://QmStaleAge"));
        identity.anchor_vc(&issuer, &subject, &BytesN::from_array(&env, &[7u8; 32]));

        credit.compute_score(&subject);
        let record = credit.get_score(&subject).unwrap();
        let computed_at = record.computed_at_ledger;
        assert!(!record.stale, "a freshly computed score must not be stale");

        // `STALE_LEDGER_AGE` is 86_400 ledgers and the check is a strict `>`,
        // so advancing exactly that many ledgers plus one crosses the threshold.
        env.ledger().set_sequence_number(computed_at + 86_400 + 1);

        let record = credit.get_score(&subject).unwrap();
        assert!(
            record.stale,
            "score older than STALE_LEDGER_AGE must be reported stale"
        );
        assert_eq!(
            record.computed_at_ledger, computed_at,
            "staleness is computed at read time; the stored ledger must not change"
        );
    }

    /// A cached score must be reported stale once the subject's identity state
    /// changes after the score was computed (here: a new VC is anchored).
    #[test]
    fn test_get_score_stale_by_identity_state_change() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register_contract(None, IdentityOracle);
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        credit.set_identity_oracle(&admin, &identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        identity.anchor_did(&subject, &String::from_str(&env, "ipfs://QmStaleIdentity"));
        identity.anchor_vc(&issuer, &subject, &BytesN::from_array(&env, &[7u8; 32]));

        credit.compute_score(&subject);
        let record = credit.get_score(&subject).unwrap();
        let computed_at = record.computed_at_ledger;
        assert!(!record.stale, "a freshly computed score must not be stale");

        // Advance one ledger so the identity mutation is strictly newer than the
        // score, then anchor a second VC for the subject.
        env.ledger().set_sequence_number(computed_at + 1);
        identity.anchor_vc(&issuer, &subject, &BytesN::from_array(&env, &[9u8; 32]));

        assert!(
            identity.get_last_state_change_ledger(&subject).unwrap() > computed_at,
            "identity mutation must be recorded after the score was computed"
        );

        let record = credit.get_score(&subject).unwrap();
        assert!(
            record.stale,
            "score must be stale after the identity state changed"
        );
        assert_eq!(
            record.computed_at_ledger, computed_at,
            "staleness is computed at read time; the stored ledger must not change"
        );
    }

    /// Deterministic scoring: identical inputs produce identical scores.
    #[test]
    fn test_compute_score_deterministic() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject_a = Address::generate(&env);
        let subject_b = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        // Identical setup for both subjects
        for subject in [&subject_a, &subject_b] {
            credit.set_vc_count(&feeder, subject, &2);
            credit.update_tx_stats(
                &feeder,
                subject,
                &TxStats {
                    volume_30d: 1_000_000_000i128,
                    tx_count_30d: 50,
                    avg_counterparties: 10,
                },
            );
            for _ in 0..8 {
                credit.record_repayment(&lender, subject, &1000, &true);
            }
            for _ in 0..2 {
                credit.record_repayment(&lender, subject, &1000, &false);
            }
        }

        let score_a = credit.compute_score(&subject_a);
        let score_b = credit.compute_score(&subject_b);

        assert_eq!(
            score_a, score_b,
            "deterministic scoring: identical inputs must produce identical scores"
        );
    }

    #[test]
    fn test_revocation_registry_missing_does_not_break_is_verified() {
        // This test verifies that the identity oracle works correctly even
        // when RevocationRegistryId is NOT configured. In this state,
        // revocations through the registry are silently ignored, but the
        // contract should still function (backward compatibility).
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);

        // Intentionally do NOT call identity.set_revocation_registry()
        // Verify get_revocation_registry returns None
        assert!(identity.get_revocation_registry().is_none());

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[210u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        assert!(identity.is_verified(&subject));
        assert_eq!(identity.get_active_vc_count(&subject), 1);

        // Revoke via revocation-registry (NOT via mark_vc_revoked)
        revocation.revoke(&issuer, &subject, &vc_hash);

        // Without registry linkage, revocations are silently ignored
        // This is the known limitation - the contract still works
        // but does not check the external registry
        assert!(identity.is_verified(&subject));
        assert_eq!(identity.get_active_vc_count(&subject), 1);
        assert!(identity.verify_vc(&subject, &vc_hash));

        // Now set the registry and confirm the revocation IS detected.
        //
        // `is_verified` / `verify_vc` perform a live cross-contract check against
        // the registry, so they reflect the revocation immediately. However,
        // `get_active_vc_count` is served from the cached `ActiveVCCount`, which is
        // only decremented through `mark_vc_revoked`. Because the registry was never
        // linked as the identity-oracle (revocation.set_identity_oracle was not
        // called), `revocation.revoke` did not invoke `mark_vc_revoked`, so the cache
        // is unchanged. The cached count is authoritative (issue #481).
        identity.set_revocation_registry(&revocation_id);

        assert!(!identity.is_verified(&subject));
        assert_eq!(identity.get_active_vc_count(&subject), 1);
        assert!(!identity.verify_vc(&subject, &vc_hash));
    }

    /// Full flow: file dispute  admin resolves  feeder re-syncs  score updates.
    ///
    /// Covers acceptance criteria for issue #244:
    /// file dispute  admin resolves  score updates.
    #[test]
    fn test_dispute_file_resolve_score_updates() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        // Feeder submits tx_stats with an inflated volume (incorrect data).
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 100_000_000_000i128,
                tx_count_30d: 500,
                avg_counterparties: 50,
            },
        );
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }
        let inflated_score = credit.compute_score(&subject);
        assert!(
            inflated_score > 300,
            "expected inflated score > 300, got {}",
            inflated_score
        );

        // Step 1: Subject files a dispute against tx_stats.
        let input_key = Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(
            &env,
            "My 30d volume is much lower; feeder data is incorrect",
        );
        credit.flag_score_input(&subject, &input_key, &reason);

        let dispute = credit.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(dispute.status, DisputeStatus::Pending);

        // Step 2: Admin accepts the dispute.
        credit.resolve_dispute(&subject, &input_key, &true);

        // Step 3: Verify DsptRslv event was emitted (feeder monitors this).
        let events = env.events().all();

        let resolved = credit.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(resolved.status, DisputeStatus::Resolved);

        let mut rslv_count = 0;
        for (id, topics, _) in events.iter() {
            if id == credit_id && !topics.is_empty() {
                let topic_res: Result<soroban_sdk::Symbol, _> =
                    topics.get(0).unwrap().try_into_val(&env);
                if let Ok(topic) = topic_res {
                    if topic == soroban_sdk::symbol_short!("DsptRslv") {
                        rslv_count += 1;
                    }
                }
            }
        }
        assert_eq!(rslv_count, 1, "expected exactly one DsptRslv event");

        // Step 4: Feeder corrects tx_stats after re-sync.
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128, // corrected realistic value
                tx_count_30d: 5,
                avg_counterparties: 2,
            },
        );

        // Step 5: Recompute score; it must reflect the corrected input.
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let corrected_score = credit.compute_score(&subject);

        assert!(
            corrected_score < inflated_score,
            "score after correction ({}) should be lower than inflated score ({})",
            corrected_score,
            inflated_score
        );
        assert!(
            corrected_score >= 300,
            "score must be >= 300, got {}",
            corrected_score
        );
    }

    /// Dispute events (topic, subject, input_key) published by the credit
    /// oracle during the most recent contract call.
    ///
    /// `env.events().all()` drains the buffer, so call this immediately after
    /// the client call under test, before any other client call.
    fn dispute_events(env: &Env, credit_id: &Address) -> Vec<(Symbol, Address, Symbol)> {
        let dispute_topics = [
            symbol_short!("DsptFild"),
            symbol_short!("DsptRslv"),
            symbol_short!("DsptRjct"),
            symbol_short!("DsptExpr"),
        ];
        let mut out = Vec::new();
        for (id, topics, data) in env.events().all().iter() {
            if id != *credit_id || topics.len() != 1 {
                continue;
            }
            let topic: Symbol = match topics.get(0).unwrap().try_into_val(env) {
                Ok(t) => t,
                Err(_) => continue,
            };
            if !dispute_topics.contains(&topic) {
                continue;
            }
            let (subject, input_key): (Address, Symbol) = data.try_into_val(env).unwrap();
            out.push((topic, subject, input_key));
        }
        out
    }

    /// Issue #956: dispute -> feeder resync, with every dispute event verified
    /// by topic AND payload rather than merely counted.
    ///
    /// 1. subject flags tx_stats     -> exactly one DsptFild(subject, tx_stats)
    /// 2. admin accepts the dispute  -> exactly one DsptRslv(subject, tx_stats),
    ///    and no DsptRjct
    /// 3. the feeder reads which input to re-fetch from the DsptRslv payload,
    ///    resubmits corrected stats, and the recomputed score drops.
    #[test]
    fn test_dispute_accepted_events_drive_feeder_resync() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        // Feeder submits inflated stats; score is computed from them.
        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 100_000_000_000i128,
                tx_count_30d: 500,
                avg_counterparties: 50,
            },
        );
        for _ in 0..5 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }
        let inflated_score = credit.compute_score(&subject);
        assert!(
            inflated_score > 300,
            "expected score > 300, got {}",
            inflated_score
        );

        // Step 1: subject flags tx_stats; exactly one DsptFild with the right payload.
        let input_key = Symbol::new(&env, "tx_stats");
        let reason = String::from_str(&env, "30d volume is far lower than reported");
        credit.flag_score_input(&subject, &input_key, &reason);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptFild"),
                subject.clone(),
                input_key.clone()
            )],
            "flag_score_input must emit exactly one DsptFild(subject, input_key)"
        );
        assert_eq!(
            credit.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Pending
        );

        // Step 2: admin accepts; exactly one DsptRslv and no DsptRjct.
        credit.resolve_dispute(&subject, &input_key, &true);
        let resolve_events = dispute_events(&env, &credit_id);
        assert_eq!(
            resolve_events,
            vec![(
                symbol_short!("DsptRslv"),
                subject.clone(),
                input_key.clone()
            )],
            "accepting a dispute must emit exactly one DsptRslv(subject, input_key)"
        );
        assert_eq!(
            credit.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Resolved
        );

        // Step 3: the feeder takes the input to re-fetch from the event payload.
        let (_, event_subject, event_key) = resolve_events[0].clone();
        assert_eq!(event_key, Symbol::new(&env, "tx_stats"));
        credit.update_tx_stats(
            &feeder,
            &event_subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 5,
                avg_counterparties: 2,
            },
        );

        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let corrected_score = credit.compute_score(&subject);
        assert!(
            corrected_score < inflated_score,
            "score after resync ({}) must be below the inflated score ({})",
            corrected_score,
            inflated_score
        );
        assert!(
            (300..=850).contains(&corrected_score),
            "score must stay within 300..=850, got {}",
            corrected_score
        );
    }

    /// Issue #956: a REJECTED dispute emits DsptRjct (not DsptRslv), so the
    /// feeder has nothing to resync and the score is unchanged.
    #[test]
    fn test_dispute_rejected_emits_dsptrjct_and_score_unchanged() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        credit.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 500_000_000i128,
                tx_count_30d: 5,
                avg_counterparties: 2,
            },
        );
        for _ in 0..3 {
            credit.record_repayment(&lender, &subject, &100_000_000i128, &true);
        }
        let score_before = credit.compute_score(&subject);

        let input_key = Symbol::new(&env, "tx_stats");
        let reason = String::from_str(&env, "I think this is too low");
        credit.flag_score_input(&subject, &input_key, &reason);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptFild"),
                subject.clone(),
                input_key.clone()
            )]
        );

        // Admin rejects: exactly one DsptRjct, and no DsptRslv for the feeder to act on.
        credit.resolve_dispute(&subject, &input_key, &false);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptRjct"),
                subject.clone(),
                input_key.clone()
            )],
            "rejecting a dispute must emit exactly one DsptRjct and no DsptRslv"
        );
        assert_eq!(
            credit.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Rejected
        );

        // No resync happened, so recomputing yields the same score.
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        assert_eq!(credit.compute_score(&subject), score_before);

        // A rejected dispute does not block filing a new one for the same key.
        credit.flag_score_input(&subject, &input_key, &reason);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptFild"),
                subject.clone(),
                input_key.clone()
            )]
        );
        assert_eq!(
            credit.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Pending
        );
    }

    /// Issue #956: disputes on different input keys resolve independently;
    /// each resolution emits an event for its own key only.
    #[test]
    fn test_dispute_keys_resolve_independently() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        let tx_key = Symbol::new(&env, "tx_stats");
        let repay_key = Symbol::new(&env, "repayment");
        let reason = String::from_str(&env, "input looks wrong");

        credit.flag_score_input(&subject, &tx_key, &reason);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(symbol_short!("DsptFild"), subject.clone(), tx_key.clone())]
        );
        credit.flag_score_input(&subject, &repay_key, &reason);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptFild"),
                subject.clone(),
                repay_key.clone()
            )]
        );

        // Accept tx_stats only: the event names tx_stats, repayment stays Pending.
        credit.resolve_dispute(&subject, &tx_key, &true);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(symbol_short!("DsptRslv"), subject.clone(), tx_key.clone())]
        );
        assert_eq!(
            credit.get_dispute(&subject, &tx_key).unwrap().status,
            DisputeStatus::Resolved
        );
        assert_eq!(
            credit.get_dispute(&subject, &repay_key).unwrap().status,
            DisputeStatus::Pending
        );
        assert_eq!(
            credit.try_flag_score_input(&subject, &repay_key, &reason),
            Err(Ok(CreditOracleError::DisputeAlreadyPending)),
            "the still-pending repayment dispute must keep blocking re-filing"
        );

        // Reject repayment: DsptRjct names repayment only.
        credit.resolve_dispute(&subject, &repay_key, &false);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptRjct"),
                subject.clone(),
                repay_key.clone()
            )]
        );
        assert_eq!(
            credit.get_dispute(&subject, &tx_key).unwrap().status,
            DisputeStatus::Resolved
        );
        assert_eq!(
            credit.get_dispute(&subject, &repay_key).unwrap().status,
            DisputeStatus::Rejected
        );
        assert_eq!(credit.list_disputes(&subject).len(), 2);
    }

    #[test]
    fn test_dispute_stats_track_resolutions_expiration_and_failures() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);
        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        assert_eq!(credit.get_dispute_stats(), DisputeStats::default());

        let tx_key = Symbol::new(&env, "tx_stats");
        let repayment_key = Symbol::new(&env, "repayment");
        let vc_key = Symbol::new(&env, "vc_count");
        let bad_key = Symbol::new(&env, "bad_key");
        let reason = String::from_str(&env, "test dispute");

        assert_eq!(
            credit.try_flag_score_input(&subject, &bad_key, &reason),
            Err(Ok(CreditOracleError::InvalidInputKey))
        );
        assert_eq!(
            credit.try_resolve_dispute(&subject, &tx_key, &true),
            Err(Ok(CreditOracleError::DisputeNotFound))
        );
        assert_eq!(credit.get_dispute_stats(), DisputeStats::default());

        credit.flag_score_input(&subject, &tx_key, &reason);
        credit.flag_score_input(&subject, &repayment_key, &reason);
        credit.flag_score_input(&subject, &vc_key, &reason);
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 3,
                accepted: 0,
                rejected: 0,
            }
        );

        assert_eq!(
            credit.try_flag_score_input(&subject, &tx_key, &reason),
            Err(Ok(CreditOracleError::DisputeAlreadyPending))
        );
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 3,
                accepted: 0,
                rejected: 0,
            }
        );

        credit.resolve_dispute(&subject, &repayment_key, &false);
        credit.resolve_dispute(&subject, &tx_key, &true);
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 1,
                accepted: 1,
                rejected: 1,
            }
        );

        assert_eq!(
            credit.try_resolve_dispute(&subject, &tx_key, &true),
            Err(Ok(CreditOracleError::DisputeNotFound))
        );
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 1,
                accepted: 1,
                rejected: 1,
            }
        );

        // A newly filed dispute can expire without changing resolved totals.
        credit.resolve_dispute(&subject, &vc_key, &true);
        credit.flag_score_input(&subject, &vc_key, &reason);
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 1,
                accepted: 2,
                rejected: 1,
            }
        );

        let expiry_ledger = env.ledger().sequence() + credit.get_dispute_timeout_ledgers();
        env.ledger()
            .set_sequence_number(expiry_ledger.saturating_sub(1));
        assert_eq!(
            credit.try_expire_dispute(&subject, &vc_key),
            Err(Ok(CreditOracleError::DisputeNotExpired))
        );
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 1,
                accepted: 2,
                rejected: 1,
            }
        );

        env.ledger().set_sequence_number(expiry_ledger);
        credit.expire_dispute(&subject, &vc_key);
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 0,
                accepted: 2,
                rejected: 1,
            }
        );
        assert_eq!(
            credit.get_dispute(&subject, &vc_key).unwrap().status,
            DisputeStatus::Expired
        );
        assert_eq!(
            credit.try_expire_dispute(&subject, &vc_key),
            Err(Ok(CreditOracleError::DisputeNotFound))
        );
        assert_eq!(
            credit.get_dispute_stats(),
            DisputeStats {
                pending: 0,
                accepted: 2,
                rejected: 1,
            }
        );
    }

    /// Subjects cannot file a dispute for an unrecognised input key.
    #[test]
    fn test_dispute_invalid_input_key_rejected_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        let bad_key = soroban_sdk::Symbol::new(&env, "bad_key");
        let reason = soroban_sdk::String::from_str(&env, "test");
        let result = credit.try_flag_score_input(&subject, &bad_key, &reason);
        assert_eq!(
            result,
            Err(Ok(CreditOracleError::InvalidInputKey)),
            "expected InvalidInputKey for unrecognised input key"
        );
    }

    /// Anti-griefing: re-filing a pending dispute for the same key is blocked.
    #[test]
    fn test_dispute_anti_griefing_duplicate_pending_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "repayment");
        let reason = soroban_sdk::String::from_str(&env, "Missed repayment was on-time");
        credit.flag_score_input(&subject, &input_key, &reason);

        let result = credit.try_flag_score_input(&subject, &input_key, &reason);
        assert_eq!(
            result,
            Err(Ok(CreditOracleError::DisputeAlreadyPending)),
            "expected DisputeAlreadyPending when re-filing a pending dispute"
        );
    }

    #[test]
    fn test_persistent_storage_ttl_survival_after_ledger_advance() {
        let env = Env::default();
        env.mock_all_auths();

        let id_oracle_id = env.register(IdentityOracle, ());
        let identity = IdentityOracleClient::new(&env, &id_oracle_id);

        let rev_reg_id = env.register(RevocationRegistry, ());
        let revocation = RevocationRegistryClient::new(&env, &rev_reg_id);

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);

        identity.initialize(&admin);
        identity.register_issuer(&issuer);

        revocation.initialize(&admin);
        identity.set_revocation_registry(&rev_reg_id);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &issuer);
        credit.register_lender(&admin, &issuer);

        // 1. Write persistent entries
        let cid = String::from_str(&env, "ipfs://QmPersistentTestDoc");
        identity.anchor_did(&subject, &cid);

        let vc_hash = BytesN::from_array(&env, &[7u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        revocation.revoke(&issuer, &subject, &vc_hash);

        credit.record_repayment(&issuer, &subject, &100i128, &true);

        // 2. Advance ledger sequence by 200,000 ledgers (~11.5 days of ledgers)
        let jump = 200_000u32;
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + jump);

        // 3. Verify persistent entries survive and remain accessible
        let retrieved_did = identity.get_did_document(&subject);
        assert_eq!(retrieved_did, Some(cid));

        let is_rev = revocation.is_revoked(&vc_hash);
        assert_eq!(is_rev, true);

        let active_count = identity.get_active_vc_count(&subject);
        assert_eq!(active_count, 0); // Revoked VC => 0 active
    }

    #[test]
    fn test_full_deployment_sequence() {
        let env = Env::default();
        env.mock_all_auths();

        // 1. Deploy all four contracts
        let credit_id = env.register(CreditOracle, ());
        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let gov_id = env.register(Governance, ());

        let credit = CreditOracleClient::new(&env, &credit_id);
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);

        credit.initialize(&admin);
        identity.initialize(&admin);
        revocation.initialize(&admin);
        gov.initialize(&admin, &credit_id, &100i128);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let feeder = Address::generate(&env);

        identity.register_issuer(&issuer);
        credit.register_feeder(&admin, &feeder);

        let cid = String::from_str(&env, "ipfs://QmTestDID");
        identity.anchor_did(&subject, &cid);

        let vc_hash = BytesN::from_array(&env, &[42u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash);

        // Ensure initially verified
        assert_eq!(identity.is_verified(&subject), true);

        revocation.revoke(&issuer, &subject, &vc_hash);

        // (a) Verify that without set_revocation_registry, revocation-registry revocations are ignored
        assert_eq!(identity.is_verified(&subject), true);

        // (b) Verify that after set_revocation_registry, they are respected
        identity.set_revocation_registry(&revocation_id);

        // Now the revocation is respected
        assert_eq!(identity.is_verified(&subject), false);

        // Call set_identity_oracle on credit-oracle
        credit.set_identity_oracle(&admin, &identity_id);

        // Verify compute_score reflects the revoked VC
        let score_revoked = credit.compute_score(&subject);

        // Add a new VC to see the score increase, showing the score reflects active VCs
        let vc_hash2 = BytesN::from_array(&env, &[43u8; 32]);
        identity.anchor_vc(&issuer, &subject, &vc_hash2);

        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let score_active = credit.compute_score(&subject);

        assert!(
            score_active > score_revoked,
            "Score should increase when an active VC is present"
        );
    }

    /// Issue #530: recency decay must lower the score of stale credentials,
    /// clamp at the configured floor, and be fully reversible.
    #[test]
    fn test_recency_decay_affects_score() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        // Decay needs `anchored_at`, which only the cross-contract path exposes.
        credit.set_identity_oracle(&admin, &identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject = Address::generate(&env);
        identity.anchor_did(&subject, &String::from_str(&env, "ipfs://QmRecency"));

        // Five generic VCs anchored at T0 => 5 x 20 = 100 undecayed VC points.
        let t0 = 1_700_000_000u64;
        let day = 86_400u64;
        env.ledger().set_timestamp(t0);
        for i in 0..5u8 {
            identity.anchor_vc(&issuer, &subject, &BytesN::from_array(&env, &[i; 32]));
        }

        let weights = credit.get_scoring_weights();
        let expected = |vc_points: u32| -> u32 {
            credit_oracle::compute_score_pure(
                vc_points,
                0,
                0,
                0,
                0,
                0,
                weights.vc_weight,
                weights.tx_weight,
                weights.repayment_weight,
                credit_oracle::MIN_SCORE,
            )
        };

        // Decay defaults to disabled: full weight, pre-#530 behavior.
        let baseline = credit.compute_score(&subject);
        assert_eq!(baseline, expected(100));

        // Enable the documented defaults: 5 bps/day with a 50% floor.
        credit.set_recency_decay(&admin, &true, &5, &5_000, &credit_oracle::MIN_SCORE);

        // 100 days old => 10_000 - 500 = 9_500 bps => 19 points per VC.
        env.ledger().set_timestamp(t0 + 100 * day);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let aged_100d = credit.compute_score(&subject);
        assert_eq!(aged_100d, expected(95));
        assert!(
            aged_100d < baseline,
            "a 100-day-old credential must score below a fresh one"
        );

        // 5 years old => 9_125 bps of decay clamps to the 5_000 bps floor.
        env.ledger().set_timestamp(t0 + 1_825 * day);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let aged_5y = credit.compute_score(&subject);
        assert_eq!(aged_5y, expected(50));
        assert!(aged_5y < aged_100d, "decay must be monotonic in age");

        // Turning decay off restores the pre-#530 score exactly.
        credit.set_recency_decay(&admin, &false, &5, &5_000, &credit_oracle::MIN_SCORE);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        assert_eq!(credit.compute_score(&subject), baseline);
    }

    #[test]
    fn test_recency_decay_preserves_score_floor_for_repayment_history() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject_with_history = Address::generate(&env);
        let subject_without_history = Address::generate(&env);

        identity.initialize(&admin);
        credit.initialize(&admin);
        credit.set_identity_oracle(&admin, &identity_id);
        identity.register_issuer(&issuer);
        credit.register_lender(&admin, &lender);

        let t0 = 1_700_000_000u64;
        env.ledger().set_timestamp(t0);
        for subject in [&subject_with_history, &subject_without_history] {
            identity.anchor_did(subject, &String::from_str(&env, "ipfs://DecayFloor"));
            for i in 0..5u8 {
                identity.anchor_vc(&issuer, subject, &BytesN::from_array(&env, &[i; 32]));
            }
        }

        credit.record_repayment(&lender, &subject_with_history, &100_000_000i128, &true);
        credit.set_recency_decay(&admin, &true, &10_000, &0, &600);

        env.ledger().set_timestamp(t0 + 86_400);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        assert_eq!(credit.compute_score(&subject_with_history), 600);
        assert_eq!(credit.compute_score(&subject_without_history), 300);
    }

    /// Full cross-contract integration test for the governance -> credit-oracle
    /// weight update flow. Deploys all four contracts, transfers credit-oracle
    /// admin to governance, creates a weight-change proposal, votes, executes
    /// (which calls propose_weights on credit-oracle), advances past the
    /// timelock, applies weights via governance, and verifies the credit-oracle
    /// weights actually changed.
    #[test]
    fn test_governance_credit_oracle_weight_update_flow() {
        let env = Env::default();
        env.mock_all_auths();

        // 1. Deploy all four contracts
        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let gov_id = env.register(Governance, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);
        let gov = GovernanceClient::new(&env, &gov_id);

        let admin = Address::generate(&env);

        // 2. Initialize all four contracts
        identity.initialize(&admin);
        credit.initialize(&admin);
        revocation.initialize(&admin);
        gov.initialize(&admin, &credit_id, &1000);

        // 3. Verify default weights before the proposal
        let default_weights = credit.get_scoring_weights();
        assert_eq!(default_weights.vc_weight, 40);
        assert_eq!(default_weights.tx_weight, 30);
        assert_eq!(default_weights.repayment_weight, 30);

        // 4. Transfer credit-oracle admin to governance contract
        credit.propose_new_admin(&gov_id);
        gov.accept_oracle_admin();

        // 5. Create a proposal with new weights
        let proposed_weights = ScoringWeights {
            vc_weight: 50,
            tx_weight: 20,
            repayment_weight: 30,
        };

        let proposer = Address::generate(&env);
        let proposal_id = gov.create_proposal(&proposer, &proposed_weights, &100, &0, &test_cid(&env));
        assert_eq!(proposal_id, 1);

        // 6. Register voters and vote
        let voter1 = Address::generate(&env);
        let voter2 = Address::generate(&env);
        gov.register_voter(&admin, &voter1, &1000);
        gov.register_voter(&admin, &voter2, &400);

        gov.vote(&voter1, &proposal_id, &true, &1000);
        gov.vote(&voter2, &proposal_id, &false, &400);

        let next_weights = ScoringWeights {
            vc_weight: 45,
            tx_weight: 25,
            repayment_weight: 30,
        };
        let next_proposal_id = gov.create_proposal(&proposer, &next_weights, &100, &0, &test_cid(&env));
        gov.vote(&voter1, &next_proposal_id, &true, &1000);

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert_eq!(proposal.votes_for, 1000);
        assert_eq!(proposal.votes_against, 400);
        assert!(!proposal.executed);

        // 7. Advance ledger past voting period
        env.ledger().with_mut(|l| {
            l.sequence_number += 101;
        });

        // 8. Execute proposal - calls propose_weights on credit-oracle
        gov.execute(&proposal_id);

        let proposal = gov.get_proposal(&proposal_id).unwrap();
        assert!(proposal.executed);

        // 9. Verify weights are NOT changed yet (timelock in effect)
        let weights_after_execute = credit.get_scoring_weights();
        assert_eq!(weights_after_execute.vc_weight, 40);
        assert_eq!(weights_after_execute.tx_weight, 30);
        assert_eq!(weights_after_execute.repayment_weight, 30);

        // 10. Verify pending weights exist
        let pending = credit.get_pending_weights();
        assert!(pending.is_some());
        let pending_record = pending.unwrap();
        assert_eq!(pending_record.weights.vc_weight, 50);
        assert_eq!(pending_record.weights.tx_weight, 20);
        assert_eq!(pending_record.weights.repayment_weight, 30);

        assert_eq!(
            gov.try_execute(&next_proposal_id),
            Err(Ok(GovernanceError::TimelockAlreadyPending))
        );

        // 11. Advance ledger past timelock (17,280 ledgers + 2 buffer)
        let jump = 17_280 + 2;
        env.as_contract(&gov_id, || {
            env.storage().persistent().extend_ttl(
                &governance::DataKey::Proposal(next_proposal_id),
                120_960,
                518_400,
            );
        });
        // Extend TTL on all four contracts to prevent archival during the jump
        env.as_contract(&identity_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&credit_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&revocation_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&gov_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.ledger().with_mut(|l| {
            l.sequence_number += jump;
        });

        // The expired pending weights no longer block a new execution.
        gov.execute(&next_proposal_id);
        assert!(gov.get_proposal(&next_proposal_id).unwrap().executed);

        let pending = credit.get_pending_weights().unwrap();
        assert_eq!(pending.weights.vc_weight, 45);
        assert_eq!(pending.weights.tx_weight, 25);
        assert_eq!(pending.weights.repayment_weight, 30);

        // 12. Advance past the replacement timelock and apply the new weights.
        env.as_contract(&identity_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&credit_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&revocation_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.as_contract(&gov_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.ledger().with_mut(|l| {
            l.sequence_number += jump;
        });
        gov.apply_weights();

        // 13. Verify credit-oracle weights actually changed
        let active_weights = credit.get_scoring_weights();
        assert_eq!(active_weights.vc_weight, 45);
        assert_eq!(active_weights.tx_weight, 25);
        assert_eq!(active_weights.repayment_weight, 30);
    }

    #[test]
    fn test_batch_update_tx_stats_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);

        credit.initialize(&admin);
        credit.register_feeder(&admin, &feeder);
        credit.register_lender(&admin, &lender);

        let subject_a = Address::generate(&env);
        let subject_b = Address::generate(&env);
        let subject_c = Address::generate(&env);

        // 1. Empty batch validation: succeeds as a no-op when feeder is authorized
        let empty_batch = soroban_sdk::Vec::new(&env);
        let empty_res = credit.try_batch_update_tx_stats(&feeder, &empty_batch);
        assert!(
            empty_res.is_ok(),
            "empty batch must succeed as a valid no-op"
        );

        // 2. Multi-subject batch update in a single atomic invocation
        let mut batch = soroban_sdk::Vec::new(&env);
        batch.push_back(SubjectTxStatsEntry {
            subject: subject_a.clone(),
            stats: TxStats {
                volume_30d: 500_000_000,
                tx_count_30d: 25,
                avg_counterparties: 5,
            },
        });
        batch.push_back(SubjectTxStatsEntry {
            subject: subject_b.clone(),
            stats: TxStats {
                volume_30d: 1_000_000_000,
                tx_count_30d: 50,
                avg_counterparties: 10,
            },
        });

        credit.batch_update_tx_stats(&feeder, &batch);

        // Verify stored stats for both subjects
        let score_a = credit.compute_score(&subject_a);
        let score_b = credit.compute_score(&subject_b);
        assert!(
            score_a > 300,
            "subject_a score should reflect updated tx stats"
        );
        assert!(
            score_b > score_a,
            "subject_b with higher tx stats should score higher"
        );

        // 3. Partial duplicate subjects in a batch: subsequent entry overwrites earlier entry
        let mut duplicate_batch = soroban_sdk::Vec::new(&env);
        duplicate_batch.push_back(SubjectTxStatsEntry {
            subject: subject_c.clone(),
            stats: TxStats {
                volume_30d: 100_000_000,
                tx_count_30d: 5,
                avg_counterparties: 2,
            },
        });
        duplicate_batch.push_back(SubjectTxStatsEntry {
            subject: subject_a.clone(),
            stats: TxStats {
                volume_30d: 800_000_000,
                tx_count_30d: 40,
                avg_counterparties: 8,
            },
        });
        duplicate_batch.push_back(SubjectTxStatsEntry {
            subject: subject_c.clone(),
            stats: TxStats {
                volume_30d: 2_000_000_000,
                tx_count_30d: 80,
                avg_counterparties: 20,
            },
        });

        credit.batch_update_tx_stats(&feeder, &duplicate_batch);

        // Advance ledger past cooldown window for score recomputation
        env.ledger().with_mut(|l| {
            l.sequence_number += 2;
        });

        let score_c = credit.compute_score(&subject_c);
        let score_a_updated = credit.compute_score(&subject_a);
        assert!(
            score_a_updated > score_a,
            "subject_a score should reflect updated higher tx volume"
        );
        assert!(
            score_c > score_a_updated,
            "subject_c score should reflect final overwritten stats in batch"
        );

        // 4. Exceeding max batch limit returns BatchTooLarge
        let mut large_batch = soroban_sdk::Vec::new(&env);
        for _ in 0..(MAX_BATCH_SIZE + 1) {
            large_batch.push_back(SubjectTxStatsEntry {
                subject: Address::generate(&env),
                stats: TxStats {
                    volume_30d: 100,
                    tx_count_30d: 1,
                    avg_counterparties: 1,
                },
            });
        }
        let too_large_res = credit.try_batch_update_tx_stats(&feeder, &large_batch);
        assert_eq!(too_large_res, Err(Ok(CreditOracleError::BatchTooLarge)));
    }

    #[test]
    fn test_batch_verify_vc_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);

        identity.initialize(&admin);
        revocation.initialize(&admin);

        // Link identity-oracle to revocation-registry
        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);

        identity.register_issuer(&issuer);

        let hash_valid1 = BytesN::from_array(&env, &[1u8; 32]);
        let hash_valid2 = BytesN::from_array(&env, &[2u8; 32]);
        let hash_revoked = BytesN::from_array(&env, &[3u8; 32]);
        let hash_unknown = BytesN::from_array(&env, &[4u8; 32]);

        // Anchor 3 credentials
        identity.anchor_vc(&issuer, &subject, &hash_valid1);
        identity.anchor_vc(&issuer, &subject, &hash_valid2);
        identity.anchor_vc(&issuer, &subject, &hash_revoked);

        // Revoke one via revocation registry
        revocation.revoke(&issuer, &subject, &hash_revoked);

        // 1. Batch verify with mixed credentials
        let mut hashes = soroban_sdk::Vec::new(&env);
        hashes.push_back(hash_valid1.clone());
        hashes.push_back(hash_revoked.clone());
        hashes.push_back(hash_unknown.clone());
        hashes.push_back(hash_valid2.clone());

        let results = identity.batch_verify_vc(&subject, &hashes);
        assert_eq!(results.len(), 4);
        assert_eq!(results.get(0).unwrap(), true);
        assert_eq!(results.get(1).unwrap(), false);
        assert_eq!(results.get(2).unwrap(), false);
        assert_eq!(results.get(3).unwrap(), true);

        // 2. Empty input returns empty output
        let empty_hashes = soroban_sdk::Vec::new(&env);
        let empty_results = identity.batch_verify_vc(&subject, &empty_hashes);
        assert_eq!(empty_results.len(), 0);
    }
    /// Issue #1160: a Pending dispute expires after the review timeout, emits
    /// `DsptExpr`, clears the pending lock, and can be re-filed.
    #[test]
    fn test_dispute_expires_after_timeout_and_allows_refile_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let credit_id = env.register(CreditOracle, ());
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        credit.initialize(&admin);

        assert_eq!(
            credit.get_dispute_timeout_ledgers(),
            credit_oracle::DEFAULT_DISPUTE_TIMEOUT_LEDGERS
        );

        let input_key = Symbol::new(&env, "tx_stats");
        let reason = String::from_str(&env, "Volume is inflated");
        let created = env.ledger().sequence();
        credit.flag_score_input(&subject, &input_key, &reason);
        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptFild"),
                subject.clone(),
                input_key.clone()
            )]
        );

        // One ledger before the timeout the dispute cannot be expired.
        env.ledger()
            .set_sequence_number(created + credit_oracle::DEFAULT_DISPUTE_TIMEOUT_LEDGERS - 1);
        assert_eq!(
            credit.try_expire_dispute(&subject, &input_key),
            Err(Ok(CreditOracleError::DisputeNotExpired))
        );
        assert_eq!(
            credit.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Pending
        );

        // At the timeout, anyone can expire it; exactly one DsptExpr is emitted
        // for the right subject and input key.
        env.ledger()
            .set_sequence_number(created + credit_oracle::DEFAULT_DISPUTE_TIMEOUT_LEDGERS);
        credit.expire_dispute(&subject, &input_key);

        assert_eq!(
            dispute_events(&env, &credit_id),
            vec![(
                symbol_short!("DsptExpr"),
                subject.clone(),
                input_key.clone()
            )],
            "expiration must emit exactly one DsptExpr for the dispute"
        );

        let expired = credit.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(expired.status, DisputeStatus::Expired);
        assert_eq!(expired.created_at_ledger, created);

        // The pending lock is cleared: re-filing succeeds and starts fresh.
        let reason2 = String::from_str(&env, "Still wrong after timeout");
        credit.flag_score_input(&subject, &input_key, &reason2);
        let refiled = credit.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(refiled.status, DisputeStatus::Pending);
        assert_eq!(refiled.created_at_ledger, env.ledger().sequence());
    }

    /// #1170: `has_credential_type` honours revocations made through the linked
    /// revocation-registry (cross-contract), per credential type.
    #[test]
    fn test_has_credential_type_respects_registry_revocation_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);
        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let kyc = Symbol::new(&env, "kyc");
        let income = Symbol::new(&env, "income");
        let kyc_hash = BytesN::from_array(&env, &[1u8; 32]);
        let income_hash = BytesN::from_array(&env, &[2u8; 32]);
        identity.anchor_vc_typed(&issuer, &subject, &kyc_hash, &kyc);
        identity.anchor_vc_typed(&issuer, &subject, &income_hash, &income);
        assert!(identity.has_credential_type(&subject, &kyc));
        assert!(identity.has_credential_type(&subject, &income));

        // Revoke the income credential through the registry only.
        revocation.revoke(&issuer, &subject, &income_hash);
        assert!(!identity.has_credential_type(&subject, &income));
        assert!(identity.has_credential_type(&subject, &kyc));

        revocation.revoke(&issuer, &subject, &kyc_hash);
        assert!(!identity.has_credential_type(&subject, &kyc));
    }

    /// #1172: pause blocks revocations (and therefore identity-oracle sees no
    /// new revocation); `unpause(admin)` resumes them immediately.
    #[test]
    fn test_revocation_registry_pause_unpause_lifecycle_integration() {
        use revocation_registry::RevocationRegistryError;

        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);
        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[5u8; 32]);
        identity.anchor_vc_typed(&issuer, &subject, &vc_hash, &Symbol::new(&env, "kyc"));

        revocation.pause();
        assert_eq!(
            revocation.try_revoke(&issuer, &subject, &vc_hash),
            Err(Ok(RevocationRegistryError::ContractPaused))
        );
        assert!(
            identity.is_verified(&subject),
            "revocation must not apply while paused"
        );

        // Wrong address cannot unpause; the real admin can.
        let intruder = Address::generate(&env);
        assert_eq!(
            revocation.try_unpause(&intruder),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        revocation.unpause(&admin);
        assert_eq!(
            revocation.try_unpause(&admin),
            Err(Ok(RevocationRegistryError::NotPaused))
        );

        revocation.revoke(&issuer, &subject, &vc_hash);
        assert!(!identity.is_verified(&subject));
    }

    /// #1175: `is_score_expired` against a score computed with a linked
    /// identity-oracle, as time passes.
    #[test]
    fn test_is_score_expired_with_linked_identity_oracle_integration() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let credit_id = env.register(CreditOracle, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        credit.initialize(&admin);
        credit.set_identity_oracle(&admin, &identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);
        let subject = Address::generate(&env);
        identity.anchor_vc(&issuer, &subject, &BytesN::from_array(&env, &[3u8; 32]));

        // Unscored subject is expired.
        let ninety_days: u64 = 90 * 86_400;
        assert!(credit.is_score_expired(&subject, &ninety_days));

        env.ledger().set_timestamp(2_000_000);
        credit.compute_score(&subject);
        assert!(!credit.is_score_expired(&subject, &ninety_days));

        env.ledger().set_timestamp(2_000_000 + ninety_days);
        assert!(
            !credit.is_score_expired(&subject, &ninety_days),
            "exactly at the limit is fresh"
        );
        env.ledger().set_timestamp(2_000_000 + ninety_days + 1);
        assert!(credit.is_score_expired(&subject, &ninety_days));
    }

    #[test]
    fn test_batch_revoke_with_subjects_syncs_identity_oracle_and_score_staleness() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let credit_id = env.register(CreditOracle, ());

        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);
        let credit = CreditOracleClient::new(&env, &credit_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);
        credit.initialize(&admin);

        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);
        credit.set_identity_oracle(&admin, &identity_id);

        let issuer = Address::generate(&env);
        identity.register_issuer(&issuer);

        let subject_a = Address::generate(&env);
        let subject_b = Address::generate(&env);
        identity.anchor_did(&subject_a, &test_cid(&env));
        identity.anchor_did(&subject_b, &test_cid(&env));

        let vc1 = BytesN::from_array(&env, &[61u8; 32]);
        let vc2 = BytesN::from_array(&env, &[62u8; 32]);
        let vc3 = BytesN::from_array(&env, &[63u8; 32]);
        identity.anchor_vc(&issuer, &subject_a, &vc1);
        identity.anchor_vc(&issuer, &subject_a, &vc2);
        identity.anchor_vc(&issuer, &subject_b, &vc3);

        assert_eq!(identity.get_active_vc_count(&subject_a), 2);
        assert_eq!(identity.get_active_vc_count(&subject_b), 1);

        let initial_ledger = 100u32;
        env.ledger().set_sequence_number(initial_ledger);
        credit.compute_score(&subject_a);
        let score_before = credit.get_score(&subject_a).unwrap();
        assert!(!score_before.stale);

        let revoke_ledger = initial_ledger + 5;
        env.ledger().set_sequence_number(revoke_ledger);

        let entries = soroban_sdk::vec![
            &env,
            BatchRevocationEntry {
                subject: subject_a.clone(),
                vc_hash: vc1.clone(),
                reason: RevocationReason::KeyCompromise as u32,
            },
            BatchRevocationEntry {
                subject: subject_b.clone(),
                vc_hash: vc3.clone(),
                reason: RevocationReason::Superseded as u32,
            },
        ];
        revocation.batch_revoke_with_subjects(&issuer, &entries);

        assert!(revocation.is_revoked(&vc1));
        assert!(!revocation.is_revoked(&vc2));
        assert!(revocation.is_revoked(&vc3));
        assert_eq!(
            revocation.get_revocation_reason(&vc1),
            Some(RevocationReason::KeyCompromise as u32)
        );
        assert_eq!(
            revocation.get_revocation_reason(&vc3),
            Some(RevocationReason::Superseded as u32)
        );

        assert!(!identity.verify_vc(&subject_a, &vc1));
        assert!(identity.verify_vc(&subject_a, &vc2));
        assert!(!identity.verify_vc(&subject_b, &vc3));

        assert_eq!(identity.get_active_vc_count(&subject_a), 1);
        assert_eq!(identity.get_active_vc_count(&subject_b), 0);
        assert!(identity.is_verified(&subject_a));
        assert!(!identity.is_verified(&subject_b));

        assert_eq!(
            identity.list_revoked_for_subject(&subject_a),
            soroban_sdk::vec![&env, vc1]
        );
        assert_eq!(
            identity.list_revoked_for_subject(&subject_b),
            soroban_sdk::vec![&env, vc3]
        );

        assert_eq!(
            identity.get_last_state_change_ledger(&subject_a),
            Some(revoke_ledger)
        );
        assert_eq!(
            identity.get_last_state_change_ledger(&subject_b),
            Some(revoke_ledger)
        );
        assert_eq!(identity.get_protocol_stats().total_vcs_revoked, 2);

        let score_after = credit.get_score(&subject_a).unwrap();
        assert!(score_after.stale);
    }

    #[test]
    fn test_batch_revoke_with_subjects_unknown_vc_rolls_back_and_rejects_untrusted() {
        let env = Env::default();
        env.mock_all_auths();

        let identity_id = env.register(IdentityOracle, ());
        let revocation_id = env.register(RevocationRegistry, ());
        let identity = IdentityOracleClient::new(&env, &identity_id);
        let revocation = RevocationRegistryClient::new(&env, &revocation_id);

        let admin = Address::generate(&env);
        identity.initialize(&admin);
        revocation.initialize(&admin);
        identity.set_revocation_registry(&revocation_id);
        revocation.set_identity_oracle(&identity_id);

        let issuer = Address::generate(&env);
        let attacker = Address::generate(&env);
        let subject = Address::generate(&env);
        identity.register_issuer(&issuer);

        let anchored_vc = BytesN::from_array(&env, &[71u8; 32]);
        let unknown_vc = BytesN::from_array(&env, &[72u8; 32]);
        identity.anchor_vc(&issuer, &subject, &anchored_vc);

        assert_eq!(
            revocation.try_batch_revoke_with_subjects(
                &attacker,
                &soroban_sdk::vec![
                    &env,
                    BatchRevocationEntry {
                        subject: subject.clone(),
                        vc_hash: anchored_vc.clone(),
                        reason: RevocationReason::AffiliationChanged as u32,
                    }
                ],
            ),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );

        let res = revocation.try_batch_revoke_with_subjects(
            &issuer,
            &soroban_sdk::vec![
                &env,
                BatchRevocationEntry {
                    subject: subject.clone(),
                    vc_hash: anchored_vc.clone(),
                    reason: RevocationReason::KeyCompromise as u32,
                },
                BatchRevocationEntry {
                    subject: subject.clone(),
                    vc_hash: unknown_vc.clone(),
                    reason: RevocationReason::Superseded as u32,
                },
            ],
        );
        assert!(
            res.is_err(),
            "batch containing unknown VC must fail when identity-oracle is linked"
        );
        assert!(!revocation.is_revoked(&anchored_vc));
        assert!(!revocation.is_revoked(&unknown_vc));
        assert_eq!(revocation.get_revocation_count(&issuer), 0);
        assert!(identity.verify_vc(&subject, &anchored_vc));
        assert_eq!(identity.get_active_vc_count(&subject), 1);
        assert_eq!(identity.get_protocol_stats().total_vcs_revoked, 0);
    }
}
