//! Unit tests for digest-listing parsing and local SHA-256 verification.

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::super::verify::{
    HASH_BUFFER_BYTES,
    VerificationStatus,
    parse_digest_listing,
    verify_collected,
};

/// Returns the lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

/// Builds one NUL-terminated listing record for `name` with digest of `content`.
fn record(name: &str, content: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{}  ./{name}", sha256_hex(content)).into_bytes();
    bytes.push(0);
    bytes
}

/// Builds a temporary UTF-8 root and a capability directory over it.
fn temp_root() -> (TempDir, Utf8PathBuf, Dir) {
    let temp = TempDir::new().expect("temp dir");
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
    let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("root opens");
    (temp, root, dir)
}

#[test]
fn a_listing_record_is_parsed_into_digest_and_relative_name() {
    let digest = sha256_hex(b"hello");
    let mut listing = format!("{digest}  ./results/a.txt").into_bytes();
    listing.push(0);

    let entries = parse_digest_listing(&listing).expect("listing parses");

    assert_eq!(entries.len(), 1);
    let entry = entries.first().expect("one entry");
    assert_eq!(entry.sha256, digest);
    assert_eq!(entry.name, b"results/a.txt".to_vec());
}

#[test]
fn an_empty_listing_has_no_entries() {
    assert_eq!(
        parse_digest_listing(b"").expect("empty listing parses"),
        Vec::new()
    );
}

#[test]
fn trailing_nul_separators_are_ignored() {
    let mut listing = record("a", b"a");
    listing.push(0);
    listing.extend_from_slice(&record("b", b"b"));

    let entries = parse_digest_listing(&listing).expect("listing parses");

    assert_eq!(entries.len(), 2);
}

#[test]
fn an_unterminated_final_record_is_rejected() {
    let mut listing = record("a", b"a");
    let truncated = sha256_hex(b"b");
    listing.extend_from_slice(truncated.as_bytes());
    listing.extend_from_slice(b"  ./b");

    let error = parse_digest_listing(&listing).expect_err("unterminated record is rejected");

    assert!(
        matches!(
            error,
            super::super::verify::VerifyError::MalformedRecord { record: 1, ref reason }
                if reason.contains("NUL-terminated")
        ),
        "expected a malformed-record error naming the missing terminator, got {error:?}"
    );
}

#[rstest]
#[case::short_digest("abc  ./a\0")]
#[case::non_hex(&format!("{}  ./a\0", "z".repeat(64)))]
#[case::missing_separator(&format!("{} ./a\0", "0".repeat(64)))]
#[case::missing_dot_slash(&format!("{}  a\0", "0".repeat(64)))]
#[case::unterminated_final_record(&format!("{}  ./a", "0".repeat(64)))]
fn malformed_records_are_rejected(#[case] listing: &str) {
    let error = parse_digest_listing(listing.as_bytes()).expect_err("record should be rejected");

    assert!(
        matches!(
            error,
            super::super::verify::VerifyError::MalformedRecord { .. }
        ),
        "expected a malformed-record error, got {error:?}"
    );
}

#[test]
fn uppercase_hex_is_normalized_to_lowercase() {
    let digest = sha256_hex(b"x").to_ascii_uppercase();
    let listing = format!("{digest}  ./a\0");

    let entries = parse_digest_listing(listing.as_bytes()).expect("listing parses");

    assert_eq!(entries.first().expect("one entry").sha256, sha256_hex(b"x"));
}

#[test]
fn a_matching_file_is_verified_with_its_size_and_digest() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    dir.write("results/a.bin", [0_u8, 1, 2, 3].as_slice())
        .expect("file writes");
    let listing = record("results/a.bin", &[0_u8, 1, 2, 3]);

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Verified);
    assert_eq!(result.reason, None);
    assert_eq!(result.files.len(), 1);
    let file = result.files.first().expect("one file");
    assert_eq!(file.path, "results/a.bin");
    assert_eq!(file.size_bytes, 4);
    assert_eq!(file.sha256, sha256_hex(&[0_u8, 1, 2, 3]));
}

#[test]
fn an_empty_collected_directory_with_an_empty_listing_is_verified() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir("results").expect("results creates");

    let result = verify_collected(root.as_std_path(), "results", b"").expect("verifies");

    assert_eq!(result.status, VerificationStatus::Verified);
    assert_eq!(result.files, Vec::new());
}

#[test]
fn a_changed_byte_is_reported_as_differing() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    dir.write("results/a.bin", b"original")
        .expect("file writes");
    let listing = record("results/a.bin", b"changed!");

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Mismatch);
    assert_eq!(result.differing, vec![String::from("results/a.bin")]);
    assert_eq!(result.missing, Vec::<String>::new());
    assert_eq!(result.unexpected, Vec::<String>::new());
    assert!(
        result
            .reason
            .is_some_and(|reason| reason.contains("differ"))
    );
}

#[test]
fn a_file_missing_locally_is_reported() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir("results").expect("results creates");
    let listing = record("results/absent.bin", b"data");

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Mismatch);
    assert_eq!(result.missing, vec![String::from("results/absent.bin")]);
    assert!(
        result
            .reason
            .is_some_and(|reason| reason.contains("missing"))
    );
}

#[test]
fn an_unexpected_local_file_is_reported() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    dir.write("results/extra.bin", b"extra")
        .expect("file writes");

    let result = verify_collected(root.as_std_path(), "results", b"").expect("verifies");

    assert_eq!(result.status, VerificationStatus::Mismatch);
    assert_eq!(result.unexpected, vec![String::from("results/extra.bin")]);
    assert!(
        result
            .reason
            .is_some_and(|reason| reason.contains("unexpected"))
    );
}

#[cfg(unix)]
#[test]
fn a_local_symlink_is_not_followed_or_expected() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    dir.symlink_contents("/etc/hostname", "results/link")
        .expect("symlink creates");

    let result = verify_collected(root.as_std_path(), "results", b"").expect("verifies");

    assert_eq!(result.status, VerificationStatus::Verified);
    assert!(
        result.files.is_empty(),
        "symlink is skipped: {:?}",
        result.files
    );
}

#[test]
fn a_non_utf8_name_in_the_listing_fails_explicitly() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir("results").expect("results creates");
    let mut listing = sha256_hex(b"x").into_bytes();
    listing.extend_from_slice(b"  ./results/");
    listing.extend_from_slice(&[0xff, 0xfe]);
    listing.push(0);

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Mismatch);
    assert!(
        result
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not valid UTF-8")),
        "an explicit UTF-8 reason is required: {:?}",
        result.reason
    );
}

#[test]
fn a_file_larger_than_the_hash_buffer_is_hashed_identically() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    let content: Vec<u8> = (0..(HASH_BUFFER_BYTES + 1234))
        .map(|index| u8::try_from(index.rem_euclid(251)).unwrap_or(0))
        .collect();
    dir.write("results/big.bin", content.as_slice())
        .expect("file writes");
    let listing = record("results/big.bin", &content);

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Verified);
    assert_eq!(
        result.files.first().expect("one file").size_bytes,
        content.len() as u64
    );
}

#[test]
fn a_duplicate_identical_digest_record_stays_verified() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    dir.write("results/a.bin", b"same").expect("file writes");
    let mut listing = record("results/a.bin", b"same");
    listing.extend_from_slice(&record("results/a.bin", b"same"));

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Verified);
    assert_eq!(result.reason, None);
}

#[test]
fn a_conflicting_duplicate_digest_record_is_a_mismatch() {
    let (_temp, root, dir) = temp_root();
    dir.create_dir_all("results").expect("results creates");
    // The local file matches the later conflicting record, which used to win
    // and produce a false `Verified`.
    dir.write("results/a.bin", b"later").expect("file writes");
    let mut listing = record("results/a.bin", b"earlier");
    listing.extend_from_slice(&record("results/a.bin", b"later"));

    let result = verify_collected(root.as_std_path(), "results", &listing).expect("verifies");

    assert_eq!(result.status, VerificationStatus::Mismatch);
    assert!(
        result
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("conflicting digests")),
        "the conflict must be named: {:?}",
        result.reason
    );
}
