//! Integrity verification: SHA-256, SHA-512 and BLAKE3.
//!
//! Hashes are streamed in 64 KiB blocks so verification works on files larger
//! than memory and never loads a download into RAM.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum IntegrityError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("unknown checksum algorithm '{0}' (supported: sha256, sha512, blake3)")]
    UnknownAlgorithm(String),
    #[error("malformed checksum '{0}' (expected '<algorithm>:<hex>' or a SHA-256 hex digest)")]
    MalformedChecksum(String),
    #[error("invalid hex digest '{0}'")]
    InvalidHex(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Algorithm {
    Sha256,
    Sha512,
    Blake3,
}

impl Algorithm {
    pub fn parse(name: &str) -> Result<Self, IntegrityError> {
        match name.to_ascii_lowercase().as_str() {
            "sha256" | "sha-256" => Ok(Algorithm::Sha256),
            "sha512" | "sha-512" => Ok(Algorithm::Sha512),
            "blake3" => Ok(Algorithm::Blake3),
            other => Err(IntegrityError::UnknownAlgorithm(other.to_string())),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Algorithm::Sha256 => "sha256",
            Algorithm::Sha512 => "sha512",
            Algorithm::Blake3 => "blake3",
        }
    }

    pub fn hex_len(&self) -> usize {
        match self {
            Algorithm::Sha256 => 64,
            Algorithm::Sha512 => 128,
            Algorithm::Blake3 => 64,
        }
    }
}

/// An expected digest, parsed from a user-supplied checksum string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checksum {
    pub algorithm: Algorithm,
    pub hex: String,
}

impl Checksum {
    /// Parse `sha256:<hex>`, `blake3:<hex>`, or a bare hex digest (SHA-256,
    /// or inferred from the length).
    pub fn parse(input: &str) -> Result<Self, IntegrityError> {
        let trimmed = input.trim();
        if let Some((alg, hex)) = trimmed.split_once(':') {
            let algorithm = Algorithm::parse(alg)?;
            return Self::from_parts(algorithm, hex);
        }
        let algorithm = match trimmed.len() {
            128 => Algorithm::Sha512,
            64 => Algorithm::Sha256,
            _ => Algorithm::Sha256,
        };
        Self::from_parts(algorithm, trimmed)
    }

    pub fn from_parts(algorithm: Algorithm, hex: &str) -> Result<Self, IntegrityError> {
        let normalized = hex.trim().to_ascii_lowercase();
        if normalized.len() != algorithm.hex_len()
            || !normalized.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err(IntegrityError::InvalidHex(hex.to_string()));
        }
        Ok(Self {
            algorithm,
            hex: normalized,
        })
    }

    /// Case-insensitive comparison against an actual digest.
    pub fn matches(&self, actual_hex: &str) -> bool {
        self.hex.eq_ignore_ascii_case(actual_hex.trim())
    }

    pub fn to_manifest_line(&self, filename: &str) -> String {
        format!("{}  {}\n", self.hex, filename)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub algorithm: Algorithm,
    pub expected: String,
    pub actual: String,
    pub matches: bool,
    pub bytes_hashed: u64,
}

/// Hash a file (streaming) with the given algorithm.
pub fn hash_file(path: &Path, algorithm: Algorithm) -> Result<String, IntegrityError> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut hasher = Hasher::new(algorithm);
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// Hash bytes in memory; used by tests and small manifests.
pub fn hash_bytes(data: &[u8], algorithm: Algorithm) -> String {
    let mut hasher = Hasher::new(algorithm);
    hasher.update(data);
    hasher.finalize_hex()
}

/// Verify a file against an expected checksum.
pub fn verify_file(path: &Path, checksum: &Checksum) -> Result<VerifyReport, IntegrityError> {
    let actual = hash_file(path, checksum.algorithm)?;
    let bytes_hashed = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Ok(VerifyReport {
        algorithm: checksum.algorithm,
        expected: checksum.hex.clone(),
        actual: actual.clone(),
        matches: checksum.matches(&actual),
        bytes_hashed,
    })
}

enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
    Blake3(blake3::Hasher),
}

impl Hasher {
    fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Sha256 => Hasher::Sha256(Sha256::new()),
            Algorithm::Sha512 => Hasher::Sha512(Sha512::new()),
            Algorithm::Blake3 => Hasher::Blake3(blake3::Hasher::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha512(h) => h.update(data),
            Hasher::Blake3(h) => {
                h.update(data);
            }
        }
    }

    fn finalize_hex(self) -> String {
        match self {
            Hasher::Sha256(h) => hex_encode(&h.finalize()),
            Hasher::Sha512(h) => hex_encode(&h.finalize()),
            Hasher::Blake3(h) => h.finalize().to_hex().to_string(),
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            hash_bytes(b"abc", Algorithm::Sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash_bytes(b"", Algorithm::Sha256),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn sha512_known_vector() {
        assert_eq!(
            hash_bytes(b"abc", Algorithm::Sha512),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn blake3_streams_identically_to_memory() {
        let dir = std::env::temp_dir().join("ude-integrity-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.bin");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut f = File::create(&path).unwrap();
        f.write_all(&data).unwrap();
        drop(f);
        assert_eq!(
            hash_file(&path, Algorithm::Blake3).unwrap(),
            hash_bytes(&data, Algorithm::Blake3)
        );
        assert_eq!(
            hash_file(&path, Algorithm::Sha256).unwrap(),
            hash_bytes(&data, Algorithm::Sha256)
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn parses_and_verifies_checksums() {
        let c = Checksum::parse(
            "sha256:BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD",
        )
        .unwrap();
        assert_eq!(c.algorithm, Algorithm::Sha256);
        assert!(c.matches("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(!c.matches("00"));
        assert!(Checksum::parse("md5:abcd").is_err());
        assert!(Checksum::parse("sha256:zzzz").is_err());
    }

    #[test]
    fn verify_detects_mismatch_on_disk() {
        let dir = std::env::temp_dir().join("ude-integrity-test-2");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("verify.bin");
        std::fs::write(&path, b"abc").unwrap();
        let good = Checksum::parse(
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .unwrap();
        let bad = Checksum::parse(
            "sha256:ca7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .unwrap();
        assert!(verify_file(&path, &good).unwrap().matches);
        let report = verify_file(&path, &bad).unwrap();
        assert!(!report.matches);
        assert_eq!(report.bytes_hashed, 3);
        std::fs::remove_file(&path).ok();
    }
}
