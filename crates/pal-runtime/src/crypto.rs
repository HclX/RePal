//! Hardware-accelerated cryptographic & integrity primitives shared across
//! native (`pal-desktop`, `pal-headless`) and browser WASM (`pal-wasm`) for `#237` RPK1 packs:
//!
//! - [`Sha256`]: Streaming FIPS 180-4 SHA-256 (also used by `pal-wasm` for chunked pack hashing).
//! - [`crc32_ieee`]: Standard IEEE 802.3 CRC-32 for per-entry plain RPK integrity.
//! - [`aes256_gcm_encrypt`] / [`aes256_gcm_decrypt`]: Standard FIPS 197 AES-256 + NIST SP 800-38D
//!   GCM (96-bit nonce, 128-bit tag, constant-time tag verification, 100% WebCrypto & Python
//!   `cryptography` interoperable).
//! - [`wrap_pack_key`] / [`unwrap_pack_key`]: Master-key AES-256-GCM wrapping of per-pack content keys.

use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use sha2::Digest;

/// Constant-time slice equality check (avoids early-exit timing leaks on auth tags).
#[inline]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ============================================================================
// IEEE 802.3 CRC-32
// ============================================================================

#[inline]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

// ============================================================================
// Streaming FIPS 180-4 SHA-256
// ============================================================================

#[derive(Clone)]
pub struct Sha256 {
    inner: sha2::Sha256,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            inner: sha2::Sha256::new(),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub fn finalize(self) -> [u8; 32] {
        self.inner.finalize().into()
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(data).into()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean = s.trim();
    if clean.len() % 2 != 0 {
        return Err("hex string must have even length".to_string());
    }
    let bytes = clean.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let nib = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(format!("invalid hex character '{}'", c as char)),
        }
    };
    for pair in bytes.chunks_exact(2) {
        out.push((nib(pair[0])? << 4) | nib(pair[1])?);
    }
    Ok(out)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256(data))
}

// ============================================================================
// FIPS 197 AES-256 + NIST SP 800-38D GCM (96-bit nonce, 128-bit tag)
// ============================================================================

/// Encrypt `plaintext` with AES-256-GCM (96-bit nonce, 128-bit tag), returning `ciphertext || tag`.
pub fn aes256_gcm_encrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let cipher = Aes256Gcm::new(key.into());
    let nonce = Nonce::from(*nonce);
    cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("AES-256-GCM encryption failed")
}

/// Decrypt `ciphertext_and_tag` (`ciphertext || 16B tag`) with AES-256-GCM.
/// Verifies the authentication tag in constant time BEFORE returning plaintext.
pub fn aes256_gcm_decrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, String> {
    if ciphertext_and_tag.len() < 16 {
        return Err("AES-256-GCM ciphertext shorter than 16-byte tag".to_string());
    }
    let cipher = Aes256Gcm::new(key.into());
    let nonce = Nonce::from(*nonce);
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext_and_tag,
                aad,
            },
        )
        .map_err(|_| "AES-256-GCM authentication failed (wrong key or tampered data)".to_string())
}

/// Derive a deterministic 96-bit RPK1 per-entry nonce from `pack_id` and `entry_index`.
/// Each pack build uses a fresh random 256-bit content key, so `(content_key, nonce)` never repeats.
pub fn derive_rpk_nonce(pack_id: &str, entry_index: u32) -> [u8; 12] {
    let h = sha256(pack_id.as_bytes());
    let mut nonce = [0u8; 12];
    nonce[..8].copy_from_slice(&h[..8]);
    nonce[8..12].copy_from_slice(&entry_index.to_le_bytes());
    nonce
}

/// Wrap a 32-byte per-pack content key under `master_key` using AES-256-GCM (`v1:<hex(nonce||ct||tag)>`).
/// Bound to `pack_id` via AAD so wrapped keys cannot be transplanted between packs.
pub fn wrap_pack_key(
    master_key: &[u8; 32],
    pack_id: &str,
    content_key: &[u8; 32],
    wrap_nonce: &[u8; 12],
) -> String {
    let aad = format!("repal-pack-key/v1\0{pack_id}");
    let ct_tag = aes256_gcm_encrypt(master_key, wrap_nonce, aad.as_bytes(), content_key);
    let mut blob = Vec::with_capacity(12 + ct_tag.len());
    blob.extend_from_slice(wrap_nonce);
    blob.extend_from_slice(&ct_tag);
    format!("v1:{}", hex_encode(&blob))
}

/// Unwrap a `v1:<hex(nonce||ct||tag)>` content key wrapped by [`wrap_pack_key`].
pub fn unwrap_pack_key(
    master_key: &[u8; 32],
    pack_id: &str,
    wrapped: &str,
) -> Result<[u8; 32], String> {
    let hex_part = wrapped
        .trim()
        .strip_prefix("v1:")
        .ok_or_else(|| "unsupported wrapped_key version (expected 'v1:...')".to_string())?;
    let blob = hex_decode(hex_part)?;
    if blob.len() != 12 + 32 + 16 {
        return Err(format!("invalid wrapped_key length {} (expected 60 bytes)", blob.len()));
    }
    let nonce: [u8; 12] = blob[..12].try_into().unwrap();
    let aad = format!("repal-pack-key/v1\0{pack_id}");
    let pt = aes256_gcm_decrypt(master_key, &nonce, aad.as_bytes(), &blob[12..])?;
    let key: [u8; 32] = pt
        .try_into()
        .map_err(|_| "unwrapped pack key is not 32 bytes".to_string())?;
    Ok(key)
}

/// Parse a 32-byte hex master key (64 hex chars, ignoring surrounding whitespace).
pub fn parse_key_hex(raw: &str) -> Result<[u8; 32], String> {
    let bytes = hex_decode(raw)?;
    bytes
        .try_into()
        .map_err(|v: Vec<u8>| format!("expected 32-byte (64 hex char) key, got {} bytes", v.len()))
}


/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let ih = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&ih);
    outer.finalize()
}

/// PBKDF2-HMAC-SHA256 (RFC 8018) producing `out.len()` bytes.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    for (block_idx, chunk) in out.chunks_mut(32).enumerate() {
        let mut msg = salt.to_vec();
        msg.extend_from_slice(&((block_idx as u32) + 1).to_be_bytes());
        let mut u = hmac_sha256(password, &msg);
        let mut t = u;
        for _ in 1..iterations.max(1) {
            u = hmac_sha256(password, &u);
            for (a, b) in t.iter_mut().zip(u.iter()) {
                *a ^= *b;
            }
        }
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
}

/// Normalize a human-entered pack passphrase so TV/remote typos in case or spacing don't matter:
/// trim, lowercase, and collapse internal whitespace runs to a single space. Must match the
/// builder (`tools/build_asset_packs.py`) and Web (`pack-manager.js`) normalization exactly.
pub fn normalize_passphrase(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

const MASTER_WRAP_AAD: &[u8] = b"repal-master-wrap/v1";

/// Unwrap the 32-byte master pack key from a manifest `master_key_wraps` entry using a passphrase.
pub fn unwrap_master_key_with_passphrase(
    passphrase: &str,
    salt_hex: &str,
    iterations: u32,
    wrapped: &str,
) -> Result<[u8; 32], String> {
    let salt = hex_decode(salt_hex)?;
    let mut kek = [0u8; 32];
    pbkdf2_hmac_sha256(
        normalize_passphrase(passphrase).as_bytes(),
        &salt,
        iterations,
        &mut kek,
    );
    let hex_part = wrapped
        .trim()
        .strip_prefix("v1:")
        .ok_or_else(|| "unsupported master_key_wraps version (expected 'v1:...')".to_string())?;
    let blob = hex_decode(hex_part)?;
    if blob.len() != 12 + 32 + 16 {
        return Err(format!("invalid master key wrap length {}", blob.len()));
    }
    let nonce: [u8; 12] = blob[..12].try_into().unwrap();
    let pt = aes256_gcm_decrypt(&kek, &nonce, MASTER_WRAP_AAD, &blob[12..])
        .map_err(|_| "wrong passphrase".to_string())?;
    pt.try_into()
        .map_err(|_| "unwrapped master key is not 32 bytes".to_string())
}

/// Wrap `master_key` under a passphrase-derived key (used by tests; the builder does the same).
pub fn wrap_master_key_with_passphrase(
    passphrase: &str,
    salt: &[u8],
    iterations: u32,
    master_key: &[u8; 32],
    nonce: &[u8; 12],
) -> String {
    let mut kek = [0u8; 32];
    pbkdf2_hmac_sha256(
        normalize_passphrase(passphrase).as_bytes(),
        salt,
        iterations,
        &mut kek,
    );
    let ct = aes256_gcm_encrypt(&kek, nonce, MASTER_WRAP_AAD, master_key);
    let mut blob = nonce.to_vec();
    blob.extend_from_slice(&ct);
    format!("v1:{}", hex_encode(&blob))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_and_hmac_match_known_vectors() {
        // RFC 4231 test case 2.
        assert_eq!(
            hex_encode(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 7914 section 11, PBKDF2-HMAC-SHA256 vector 1.
        let mut out = [0u8; 64];
        pbkdf2_hmac_sha256(b"passwd", b"salt", 1, &mut out);
        assert_eq!(
            hex_encode(&out),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783"
        );
    }

    #[test]
    fn unwraps_python_builder_passphrase_wrap() {
        // Produced by tools/build_asset_packs.py (normalize + hashlib.pbkdf2_hmac + AES-GCM).
        let k = unwrap_master_key_with_passphrase(
            "xian jian qi xia",
            "726570616c2d746573742d73616c7421",
            2000,
            "v1:6e6f6e63652d3132627974658e6ae6420037fbefcd9e7aa75ca919bc05658bc8afe8c714d303c4cceba501bc6bd3a5757b86e01cf162f1a772f4ebda",
        )
        .unwrap();
        let expect: Vec<u8> = (0u8..32).collect();
        assert_eq!(k.to_vec(), expect);
    }

    #[test]
    fn passphrase_wrap_roundtrip_normalizes_case_and_spaces() {
        let master = [0x42u8; 32];
        let w = wrap_master_key_with_passphrase(
            "Xian Jian  1995",
            b"saltsaltsaltsalt",
            1000,
            &master,
            &[7u8; 12],
        );
        let salt_hex = hex_encode(b"saltsaltsaltsalt");
        assert_eq!(
            unwrap_master_key_with_passphrase("  xian   JIAN 1995 ", &salt_hex, 1000, &w).unwrap(),
            master
        );
        assert!(unwrap_master_key_with_passphrase("xian jian 1996", &salt_hex, 1000, &w).is_err());
    }

    #[test]
    fn sha256_and_crc32_match_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Streaming update matches single-shot
        let mut h = Sha256::new();
        h.update(b"a");
        h.update(b"bc");
        assert_eq!(hex_encode(&h.finalize()), sha256_hex(b"abc"));

        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn aes256_gcm_matches_nist_sp800_38d_test_cases_13_to_16() {
        // NIST SP 800-38D Test Case 13: K=0, IV=0, P=empty, A=empty
        let k0 = [0u8; 32];
        let iv0 = [0u8; 12];
        let ct13 = aes256_gcm_encrypt(&k0, &iv0, b"", b"");
        assert_eq!(hex_encode(&ct13), "530f8afbc74536b9a963b4f1c4cb738b");
        assert_eq!(aes256_gcm_decrypt(&k0, &iv0, b"", &ct13).unwrap(), b"");

        // NIST SP 800-38D Test Case 14: K=0, IV=0, P=16 zero bytes, A=empty
        let ct14 = aes256_gcm_encrypt(&k0, &iv0, b"", &[0u8; 16]);
        assert_eq!(
            hex_encode(&ct14),
            "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919"
        );
        assert_eq!(aes256_gcm_decrypt(&k0, &iv0, b"", &ct14).unwrap(), [0u8; 16]);

        // NIST SP 800-38D Test Case 16: non-zero key, IV, plaintext, AND AAD
        let k16: [u8; 32] = hex_decode("feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308")
            .unwrap()
            .try_into()
            .unwrap();
        let iv16: [u8; 12] = hex_decode("cafebabefacedbaddecaf888")
            .unwrap()
            .try_into()
            .unwrap();
        let pt16 = hex_decode(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
        )
        .unwrap();
        let aad16 = hex_decode("feedfacedeadbeeffeedfacedeadbeefabaddad2").unwrap();
        let ct16 = aes256_gcm_encrypt(&k16, &iv16, &aad16, &pt16);
        let expected_ct = "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662";
        let expected_tag = "76fc6ece0f4e1768cddf8853bb2d551b";
        assert_eq!(hex_encode(&ct16), format!("{expected_ct}{expected_tag}"));
        assert_eq!(aes256_gcm_decrypt(&k16, &iv16, &aad16, &ct16).unwrap(), pt16);

        // Tamper check: flipping 1 bit in ciphertext, tag, or AAD fails
        let mut bad_ct = ct16.clone();
        bad_ct[5] ^= 1;
        assert!(aes256_gcm_decrypt(&k16, &iv16, &aad16, &bad_ct).is_err());
        let mut bad_tag = ct16.clone();
        *bad_tag.last_mut().unwrap() ^= 0x80;
        assert!(aes256_gcm_decrypt(&k16, &iv16, &aad16, &bad_tag).is_err());
        assert!(aes256_gcm_decrypt(&k16, &iv16, b"wrong-aad", &ct16).is_err());
    }

    #[test]
    fn key_wrap_unwrap_binds_pack_id() {
        let master = [0x42u8; 32];
        let content = [0x99u8; 32];
        let nonce = [0x11u8; 12];
        let wrapped = wrap_pack_key(&master, "ch01a-yuhang", &content, &nonce);
        assert_eq!(unwrap_pack_key(&master, "ch01a-yuhang", &wrapped).unwrap(), content);
        assert!(unwrap_pack_key(&master, "ch02-suzhou", &wrapped).is_err());
        assert!(unwrap_pack_key(&[0x43u8; 32], "ch01a-yuhang", &wrapped).is_err());
    }
}
