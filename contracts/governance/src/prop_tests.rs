//! Property-based tests for governance quorum math, voter-weight accounting
//! and vote-tally monotonicity.
//!
//! Run with: `cargo test -p governance`

use crate::{Governance, GovernanceClient, GovernanceError, ScoringWeights, QUORUM_BPS_DENOMINATOR};
use credit_oracle::{CreditOracle, CreditOracleClient};
use proptest::prelude::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    Address, Env, String, Vec,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn valid_weights() -> ScoringWeights {
    ScoringWeights {
        vc_weight: 40,
        tx_weight: 30,
        repayment_weight: 30,
    }
}

fn metadata_cid(env: &Env) -> String {
    String::from_str(env, "ipfs://QmPropTestMetadataCID123456789")
}

/// Weight mutation used by the registered-weight model property.
#[derive(Clone, Debug)]
enum WeightOpModel {
    Register { idx: usize, weight: i128 },
    Update { idx: usize, weight: i128 },
    Deregister { idx: usize },
}

fn setup<'a>(env: &'a Env, oracle: &Address) -> (GovernanceClient<'a>, Address) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let gov_id = env.register(Governance, ());
    let client = GovernanceClient::new(env, &gov_id);
    client.initialize(&admin, oracle, &1);
    (client, admin)
}

fn register_voters(
    env: &Env,
    client: &GovernanceClient<'_>,
    admin: &Address,
    weights: &[i128],
) -> Vec<Address> {
    let mut voters = Vec::new(env);
    for weight in weights {
        let voter = Address::generate(env);
        client.register_voter(admin, &voter, weight);
        voters.push_back(voter);
    }
    voters
}

fn weight_ops() -> impl Strategy<Value = std::vec::Vec<WeightOpModel>> {
    let op = prop_oneof![
        (0usize..4, 1i128..=1_000i128)
            .prop_map(|(idx, weight)| WeightOpModel::Register { idx, weight }),
        (0usize..4, 0i128..=1_000i128)
            .prop_map(|(idx, weight)| WeightOpModel::Update { idx, weight }),
        (0usize..4).prop_map(|idx| WeightOpModel::Deregister { idx }),
    ];
    proptest::collection::vec(op, 0..=24)
}

// ---------------------------------------------------------------------------
// Quorum math
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Proposal quorum in basis-point mode snapshots
    /// `floor(total_registered_weight * bps / 10_000)` at creation time and
    /// can never exceed the total registered weight.
    #[test]
    fn prop_quorum_bps_snapshot(
        weights in proptest::collection::vec(1i128..=1_000_000i128, 1..=4),
        bps in 1u32..=QUORUM_BPS_DENOMINATOR,
    ) {
        let env = Env::default();
        let oracle = Address::generate(&env);
        let (client, admin) = setup(&env, &oracle);
        let _voters = register_voters(&env, &client, &admin, &weights);
        let total: i128 = weights.iter().sum();

        client.set_quorum_bps(&admin, &bps);
        let id = client.create_proposal(
            &admin, &valid_weights(), &10u32, &0u32, &metadata_cid(&env),
        );
        let proposal = client.get_proposal(&id).unwrap();

        prop_assert_eq!(
            proposal.quorum_required,
            total * i128::from(bps) / i128::from(QUORUM_BPS_DENOMINATOR)
        );
        prop_assert!(proposal.quorum_required >= 0);
        prop_assert!(proposal.quorum_required <= total);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Proposal quorum in percentage mode snapshots
    /// `floor(total_registered_weight * percent / 100)` at creation time and a
    /// 100 percent quorum equals the full registered weight.
    #[test]
    fn prop_quorum_percent_snapshot(
        weights in proptest::collection::vec(1i128..=1_000_000i128, 1..=4),
        percent in 1u32..=100u32,
    ) {
        let env = Env::default();
        let oracle = Address::generate(&env);
        let (client, admin) = setup(&env, &oracle);
        let _voters = register_voters(&env, &client, &admin, &weights);
        let total: i128 = weights.iter().sum();

        client.set_quorum_percent(&admin, &percent);
        let id = client.create_proposal(
            &admin, &valid_weights(), &10u32, &0u32, &metadata_cid(&env),
        );
        let proposal = client.get_proposal(&id).unwrap();

        prop_assert_eq!(
            proposal.quorum_required,
            total * i128::from(percent) / 100
        );
        prop_assert!(proposal.quorum_required <= total);
    }
}

// ---------------------------------------------------------------------------
// Voter weight invariants
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// `TotalRegisteredWeight` always equals the sum of current voter weights
    /// across arbitrary sequences of register / update / deregister calls, and
    /// a zero weight is reported as an unregistered voter.
    #[test]
    fn prop_total_registered_weight_tracks_model(ops in weight_ops()) {
        let env = Env::default();
        let oracle = Address::generate(&env);
        let (client, admin) = setup(&env, &oracle);
        let voters = [
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
        ];
        let mut model = [0i128; 4];

        for op in ops {
            match op {
                WeightOpModel::Register { idx, weight } => {
                    client.register_voter(&admin, &voters[idx], &weight);
                    model[idx] = weight;
                }
                WeightOpModel::Update { idx, weight } => {
                    client.update_voter_weight(&admin, &voters[idx], &weight);
                    model[idx] = weight;
                }
                WeightOpModel::Deregister { idx } => {
                    client.deregister_voter(&admin, &voters[idx]);
                    model[idx] = 0;
                }
            }

            let expected_total: i128 = model.iter().sum();
            prop_assert_eq!(client.get_total_registered_weight(), expected_total);
            for i in 0..4 {
                let expected = if model[i] == 0 { None } else { Some(model[i]) };
                prop_assert_eq!(client.get_voter_weight(&voters[i]), expected);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Vote tally monotonicity and per-voter weight accounting
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Tallies only ever grow, each voter's used weight never exceeds their
    /// registered weight, and `votes_for + votes_against` equals the sum of
    /// all used voter weight at every step.
    #[test]
    fn prop_vote_tally_monotone_and_accounted(
        weights in proptest::collection::vec(1i128..=100i128, 3..=3),
        votes in proptest::collection::vec(
            (0usize..3, any::<bool>(), 1i128..=100i128), 0..=10,
        ),
    ) {
        let env = Env::default();
        let oracle = Address::generate(&env);
        let (client, admin) = setup(&env, &oracle);
        let voters = register_voters(&env, &client, &admin, &weights);
        let id = client.create_proposal(
            &admin, &valid_weights(), &10u32, &0u32, &metadata_cid(&env),
        );

        let mut used = [0i128; 3];
        let mut model_for = 0i128;
        let mut model_against = 0i128;
        let mut previous_for = 0i128;
        let mut previous_against = 0i128;

        for (idx, vote_for, amount) in votes {
            let voter = voters.get(idx as u32).unwrap();
            let available = weights[idx] - used[idx];
            let result = client.try_vote(&voter, &id, &vote_for, &amount);

            if amount <= available {
                prop_assert!(result.is_ok());
                used[idx] += amount;
                if vote_for {
                    model_for += amount;
                } else {
                    model_against += amount;
                }
            } else {
                prop_assert_eq!(result, Err(Ok(GovernanceError::InsufficientVoteWeight)));
            }

            let proposal = client.get_proposal(&id).unwrap();
            prop_assert_eq!(proposal.votes_for, model_for);
            prop_assert_eq!(proposal.votes_against, model_against);
            prop_assert!(proposal.votes_for >= previous_for);
            prop_assert!(proposal.votes_against >= previous_against);
            previous_for = proposal.votes_for;
            previous_against = proposal.votes_against;

            for i in 0..3 {
                let voter = voters.get(i as u32).unwrap();
                prop_assert_eq!(client.get_vote_weight_used(&id, &voter), used[i]);
                prop_assert_eq!(
                    client.get_available_vote_weight(&id, &voter),
                    weights[i] - used[i]
                );
            }
            prop_assert_eq!(
                proposal.votes_for + proposal.votes_against,
                used.iter().sum::<i128>()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Execute gate: majority first, then quorum
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// `execute` succeeds exactly when the proposal has more for-votes than
    /// against-votes and total votes meet the snapshotted quorum; otherwise it
    /// fails with `ProposalRejected` or `QuorumNotMet` respectively.
    #[test]
    fn prop_execute_requires_majority_and_quorum(
        weights in proptest::collection::vec(1i128..=100i128, 3..=3),
        votes in proptest::collection::vec(
            (0usize..3, any::<bool>(), 1i128..=100i128), 0..=6,
        ),
    ) {
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let oracle_id = env.register(CreditOracle, ());
        let oracle = CreditOracleClient::new(&env, &oracle_id);
        oracle.initialize(&admin);

        let gov_id = env.register(Governance, ());
        let client = GovernanceClient::new(&env, &gov_id);
        client.initialize(&admin, &oracle_id, &1);
        oracle.propose_new_admin(&gov_id);
        client.accept_oracle_admin();

        let voters = register_voters(&env, &client, &admin, &weights);
        let total: i128 = weights.iter().sum();
        let quorum = (total / 2).max(1);
        client.set_quorum(&admin, &quorum);

        let id = client.create_proposal(
            &admin, &valid_weights(), &10u32, &5u32, &metadata_cid(&env),
        );

        let mut used = [0i128; 3];
        for (idx, vote_for, amount) in votes {
            let voter = voters.get(idx as u32).unwrap();
            if amount <= weights[idx] - used[idx] {
                client.vote(&voter, &id, &vote_for, &amount);
                used[idx] += amount;
            } else {
                prop_assert_eq!(
                    client.try_vote(&voter, &id, &vote_for, &amount),
                    Err(Ok(GovernanceError::InsufficientVoteWeight))
                );
            }
        }

        let proposal = client.get_proposal(&id).unwrap();
        let expected_error = if proposal.votes_for <= proposal.votes_against {
            Some(GovernanceError::ProposalRejected)
        } else if proposal.votes_for + proposal.votes_against < proposal.quorum_required {
            Some(GovernanceError::QuorumNotMet)
        } else {
            None
        };

        env.ledger().with_mut(|ledger| ledger.sequence_number = 1_000);
        let result = client.try_execute(&id);
        match expected_error {
            None => prop_assert!(result.is_ok()),
            Some(expected) => match result {
                Err(Ok(actual)) => prop_assert_eq!(actual, expected),
                _ => prop_assert!(false, "expected a typed governance error"),
            },
        }
    }
}
