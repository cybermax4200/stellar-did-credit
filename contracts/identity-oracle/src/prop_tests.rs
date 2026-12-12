//! Property-based tests for CID validation and the active-VC-count invariant.
//!
//! Run with: `cargo test -p identity-oracle`
//!
//! The invariant under test: across any sequence of anchors, revocations,
//! deactivations and reactivations, the cached `ActiveVCCount` stays equal to
//! the number of anchored records that are not revoked, and `is_verified`
//! stays consistent with (not deactivated) and (at least one active VC).

use crate::{IdentityOracle, IdentityOracleClient, IdentityOracleError, MAX_CID_LENGTH};
use proptest::prelude::*;
use soroban_sdk::{testutils::Address as _, Address, BytesN, Env, String};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// ASCII printable bytes, safe to embed in a `soroban_sdk::String`.
fn ascii_bytes(max_len: usize) -> impl Strategy<Value = std::vec::Vec<u8>> {
    proptest::collection::vec(0x20u8..0x7fu8, 0..=max_len)
}

/// Build a CID of exactly `total_len` bytes starting with `prefix` (truncated
/// if `total_len` is shorter), filled with `suffix` bytes and then `b'x'`.
fn cid_string(env: &Env, prefix: &[u8], total_len: u32, suffix: &[u8]) -> String {
    let total = total_len as usize;
    let mut bytes = [b'x'; 256];
    let mut len = 0usize;
    for &b in prefix {
        if len == total {
            break;
        }
        bytes[len] = b;
        len += 1;
    }
    let mut i = 0usize;
    while len < total {
        bytes[len] = if i < suffix.len() { suffix[i] } else { b'x' };
        len += 1;
        i += 1;
    }
    let s = core::str::from_utf8(&bytes[..total]).unwrap();
    String::from_str(env, s)
}

fn setup(env: &Env) -> (IdentityOracleClient<'_>, Address, Address, Address) {
    env.mock_all_auths();
    let contract_id = env.register(IdentityOracle, ());
    let client = IdentityOracleClient::new(env, &contract_id);
    let admin = Address::generate(env);
    let issuer = Address::generate(env);
    let subject = Address::generate(env);
    client.initialize(&admin);
    client.register_issuer(&issuer);
    (client, admin, issuer, subject)
}

// ---------------------------------------------------------------------------
// CID validation
// ---------------------------------------------------------------------------

const VALID_PREFIXES: [&[u8]; 3] = [b"ipfs://", b"bafy", b"Qm"];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A CID whose length is in `7..=MAX_CID_LENGTH` and whose prefix is one
    /// of `ipfs://`, `bafy`, `Qm` is accepted and stored verbatim.
    #[test]
    fn prop_valid_cid_accepted_and_stored(
        prefix_idx in 0usize..VALID_PREFIXES.len(),
        total_len in 7u32..=MAX_CID_LENGTH,
        suffix in ascii_bytes(140),
    ) {
        let env = Env::default();
        let (client, _admin, _issuer, subject) = setup(&env);
        let cid = cid_string(&env, VALID_PREFIXES[prefix_idx], total_len, &suffix);

        prop_assert!(client.try_anchor_did(&subject, &cid).is_ok());
        prop_assert!(client.has_anchored_did(&subject));
        prop_assert_eq!(client.get_did_document(&subject), Some(cid));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// With a valid prefix, acceptance is exactly the length window
    /// `7..=MAX_CID_LENGTH`; everything else is `InvalidCID` and stores nothing.
    #[test]
    fn prop_cid_length_window_enforced(
        prefix_idx in 0usize..VALID_PREFIXES.len(),
        total_len in 0u32..=200u32,
        suffix in ascii_bytes(200),
    ) {
        let env = Env::default();
        let (client, _admin, _issuer, subject) = setup(&env);
        let cid = cid_string(&env, VALID_PREFIXES[prefix_idx], total_len, &suffix);

        let result = client.try_anchor_did(&subject, &cid);
        if (7..=MAX_CID_LENGTH).contains(&total_len) {
            prop_assert!(result.is_ok());
            prop_assert!(client.has_anchored_did(&subject));
        } else {
            prop_assert_eq!(result, Err(Ok(IdentityOracleError::InvalidCID)));
            prop_assert!(!client.has_anchored_did(&subject));
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// With a valid length, any prefix other than the three accepted ones is
    /// rejected with `InvalidCID`.
    #[test]
    fn prop_cid_prefix_required(
        prefix_idx in 0usize..5usize,
        total_len in 7u32..=MAX_CID_LENGTH,
        suffix in ascii_bytes(140),
    ) {
        const INVALID_PREFIXES: [&[u8]; 5] = [b"Z", b"x", b"http://", b"ipx://", b"Bafy"];
        let env = Env::default();
        let (client, _admin, _issuer, subject) = setup(&env);
        let cid = cid_string(&env, INVALID_PREFIXES[prefix_idx], total_len, &suffix);

        prop_assert_eq!(
            client.try_anchor_did(&subject, &cid),
            Err(Ok(IdentityOracleError::InvalidCID))
        );
        prop_assert!(!client.has_anchored_did(&subject));
    }
}

// ---------------------------------------------------------------------------
// Active VC count invariant across anchor / revoke / deactivate / reactivate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum VcOp {
    Anchor(u8),
    Revoke(u8),
    Deactivate,
    Reactivate,
}

fn vc_op() -> impl Strategy<Value = VcOp> {
    prop_oneof![
        4 => (0u8..8u8).prop_map(VcOp::Anchor),
        4 => (0u8..8u8).prop_map(VcOp::Revoke),
        1 => Just(VcOp::Deactivate),
        1 => Just(VcOp::Reactivate),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn prop_active_vc_count_matches_model(ops in proptest::collection::vec(vc_op(), 0..=20)) {
        let env = Env::default();
        let (client, _admin, issuer, subject) = setup(&env);

        // Model state, indexed by the 8 possible VC hashes.
        let mut anchored = [false; 8];
        let mut revoked = [false; 8];
        let mut deactivated = false;

        for op in ops {
            match op {
                VcOp::Anchor(h) => {
                    let hash = BytesN::from_array(&env, &[h; 32]);
                    prop_assert!(client.try_anchor_vc(&issuer, &subject, &hash).is_ok());
                    anchored[h as usize] = true;
                }
                VcOp::Revoke(h) => {
                    let hash = BytesN::from_array(&env, &[h; 32]);
                    let result = client.try_mark_vc_revoked(&issuer, &subject, &hash);
                    if anchored[h as usize] {
                        prop_assert!(result.is_ok());
                        revoked[h as usize] = true;
                    } else {
                        prop_assert_eq!(result, Err(Ok(IdentityOracleError::VCNotFound)));
                    }
                }
                VcOp::Deactivate => {
                    let active_before = (0..8)
                        .filter(|&i| anchored[i] && !revoked[i])
                        .count() as u32;
                    let transitioned = client.deactivate_identity(&subject);
                    prop_assert_eq!(transitioned, active_before);
                    for i in 0..8 {
                        if anchored[i] {
                            revoked[i] = true;
                        }
                    }
                    deactivated = true;
                }
                VcOp::Reactivate => {
                    client.reactivate_identity(&subject);
                    deactivated = false;
                }
            }

            let expected_active = (0..8)
                .filter(|&i| anchored[i] && !revoked[i])
                .count() as u32;
            let expected_total = anchored.iter().filter(|a| **a).count() as u32;

            prop_assert_eq!(client.get_active_vc_count(&subject), expected_active);
            prop_assert_eq!(client.get_total_vc_count(&subject), expected_total);
            prop_assert_eq!(client.get_vc_details(&subject).len(), expected_active);
            prop_assert_eq!(client.is_deactivated(&subject), deactivated);
            prop_assert_eq!(
                client.is_verified(&subject),
                !deactivated && expected_active > 0
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Revoking an already-revoked VC is idempotent: the active count never
    /// underflows or decreases twice for the same hash.
    #[test]
    fn prop_revoke_is_idempotent(hash_byte in 0u8..8u8, repeats in 1u32..=8u32) {
        let env = Env::default();
        let (client, _admin, issuer, subject) = setup(&env);
        let hash = BytesN::from_array(&env, &[hash_byte; 32]);

        client.anchor_vc(&issuer, &subject, &hash);
        prop_assert_eq!(client.get_active_vc_count(&subject), 1);

        for _ in 0..repeats {
            prop_assert!(client.try_mark_vc_revoked(&issuer, &subject, &hash).is_ok());
            prop_assert_eq!(client.get_active_vc_count(&subject), 0);
        }
    }
}
