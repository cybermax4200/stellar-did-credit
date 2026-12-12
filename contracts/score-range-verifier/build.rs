use ark_bls12_381::{G1Affine, G2Affine};
use ark_serialize::CanonicalDeserialize;
use std::{env, fs, path::PathBuf};

/// Sizes of the uncompressed BLS12-381 points in the VK files.
const G1_SIZE: usize = 96;
const G2_SIZE: usize = 192;

/// `NUM_PUBLIC_INPUTS + 1` points: one per public input plus the constant term.
const GAMMA_ABC_POINTS: usize = 9;

/// Layout of each `.bin` VK file (1536 bytes); must match the verifier crate:
/// alpha G1 || beta G2 || gamma G2 || delta G2 || gamma_abc[0..=8] G1.
const VK_SIZE: usize = G1_SIZE + G2_SIZE * 3 + G1_SIZE * GAMMA_ABC_POINTS;

fn check_g1(bytes: &[u8], which: &str, name: &str) {
    assert_eq!(bytes.len(), G1_SIZE, "wrong size for {which} {name}");
    // `deserialize_uncompressed` validates on-curve and subgroup membership;
    // the explicit assert keeps the subgroup requirement obvious.
    let point = G1Affine::deserialize_uncompressed(bytes)
        .unwrap_or_else(|_| panic!("invalid G1 point {which} {name}"));
    assert!(
        point.is_in_correct_subgroup_assuming_on_curve(),
        "G1 point not in prime-order subgroup {which} {name}"
    );
}

fn check_g2(bytes: &[u8], which: &str, name: &str) {
    assert_eq!(bytes.len(), G2_SIZE, "wrong size for {which} {name}");
    let point = G2Affine::deserialize_uncompressed(bytes)
        .unwrap_or_else(|_| panic!("invalid G2 point {which} {name}"));
    assert!(
        point.is_in_correct_subgroup_assuming_on_curve(),
        "G2 point not in prime-order subgroup {which} {name}"
    );
}

fn check_key(bytes: &[u8], which: &str) {
    assert_eq!(bytes.len(), VK_SIZE, "wrong size for {which}");
    check_g1(&bytes[0..G1_SIZE], which, "alpha");
    check_g2(&bytes[G1_SIZE..G1_SIZE + G2_SIZE], which, "beta");
    let g2_start = G1_SIZE + G2_SIZE;
    check_g2(&bytes[g2_start..g2_start + G2_SIZE], which, "gamma");
    let g2_start = g2_start + G2_SIZE;
    check_g2(&bytes[g2_start..g2_start + G2_SIZE], which, "delta");
    let abc_start = g2_start + G2_SIZE;
    for i in 0..GAMMA_ABC_POINTS {
        let start = abc_start + i * G1_SIZE;
        check_g1(
            &bytes[start..start + G1_SIZE],
            which,
            &format!("gamma_abc_{i}"),
        );
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src/vk_threshold.bin");
    println!("cargo:rerun-if-changed=src/vk_tier.bin");
    let src_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("src");

    // Validate both embedded keys: the threshold circuit's and the tier-band
    // circuit's. Each must be well-formed and on the curve / in the subgroup.
    for (file, which) in [
        ("vk_threshold.bin", "threshold VK"),
        ("vk_tier.bin", "tier VK"),
    ] {
        let bytes = fs::read(src_dir.join(file)).expect("read verification key");
        check_key(&bytes, which);
    }
}
