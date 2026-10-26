//! Cryptographic primitives: credential encryption, key derivation, token generation,
//! and password hashing.
//!
//! `MASTER_BUILD.md` Part 9 items 1 and 2 live here. Two rules drive every choice below:
//!
//! * A customer's provider key is the most dangerous thing we hold. It is encrypted with
//!   AES-256-GCM under a key that never touches the database, and it is never returned to
//!   a browser in any form.
//! * Our own API keys are not stored. We keep a SHA-256 hash and a display prefix, so a
//!   database disclosure does not hand an attacker working credentials. The one exception
//!   is opt-in per organisation (`allow_key_reveal`, off by default, audit A-008): a copy
//!   encrypted under that organisation's HKDF-derived key, so it can be revealed again.
//!
//! The master key is rotatable: [`MasterKeys`] encrypts under the current key and
//! decrypts under the current or any previous one (audit A-039).

use crate::error::{AegisError, Result};
use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Prefix identifying an Aegis secret API key.
pub const API_KEY_PREFIX: &str = "aegis_sk_";
/// Prefix identifying an Aegis session token.
pub const SESSION_TOKEN_PREFIX: &str = "aegis_st_";
/// Prefix identifying an Aegis SCIM provisioning token.
///
/// Deliberately distinct from [`API_KEY_PREFIX`] even though the two are generated
/// identically — a SCIM token can deprovision every member of an organisation, so it
/// should be visually distinguishable at a glance (in a log line, a secrets manager, a
/// screen-share) from an ordinary key that only calls a chat endpoint.
pub const SCIM_TOKEN_PREFIX: &str = "aegis_scim_";
/// Number of random characters after the prefix. 43 base62 characters carry ~256 bits.
pub const API_KEY_RANDOM_LEN: usize = 43;
/// Characters shown in the dashboard so a user can tell two keys apart.
pub const KEY_PREFIX_DISPLAY_LEN: usize = 16;

/// AES-256-GCM nonce length in bytes.
const NONCE_LEN: usize = 12;

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// A freshly minted API key. The plaintext exists only in this struct, only once.
#[derive(Debug, Clone)]
pub struct GeneratedKey {
    /// Full key, shown to the user exactly once at creation and never persisted.
    pub plaintext: String,
    /// First [`KEY_PREFIX_DISPLAY_LEN`] characters, safe to store and display.
    pub prefix: String,
    /// SHA-256 hex digest — the only form we keep.
    pub hash: String,
}

/// Generate a new API key using the OS CSPRNG.
///
/// Rejection sampling keeps the base62 alphabet uniform; the naive `% 62` would make the
/// first two characters of the alphabet measurably more likely.
pub fn generate_api_key() -> GeneratedKey {
    let random = random_base62(API_KEY_RANDOM_LEN);
    let plaintext = format!("{API_KEY_PREFIX}{random}");
    let prefix = plaintext.chars().take(KEY_PREFIX_DISPLAY_LEN).collect();
    let hash = hash_token(&plaintext);
    GeneratedKey {
        plaintext,
        prefix,
        hash,
    }
}

/// Generate a session token. Same construction as an API key, different prefix so the two
/// are never confused in a log or a lookup.
pub fn generate_session_token() -> GeneratedKey {
    let random = random_base62(API_KEY_RANDOM_LEN);
    let plaintext = format!("{SESSION_TOKEN_PREFIX}{random}");
    let prefix = plaintext.chars().take(KEY_PREFIX_DISPLAY_LEN).collect();
    let hash = hash_token(&plaintext);
    GeneratedKey {
        plaintext,
        prefix,
        hash,
    }
}

/// Generate a new SCIM provisioning token.
///
/// The token, hashed and stored in `scim_tokens`, was always mintable this way in the
/// repository layer — `repo::create_scim_token` existed and was tested. Nothing in the
/// management API ever called it, so a customer wanting SCIM had no way to get a token
/// without a direct database write on our side. Found in the enterprise readiness audit.
pub fn generate_scim_token() -> GeneratedKey {
    let random = random_base62(API_KEY_RANDOM_LEN);
    let plaintext = format!("{SCIM_TOKEN_PREFIX}{random}");
    let prefix = plaintext.chars().take(KEY_PREFIX_DISPLAY_LEN).collect();
    let hash = hash_token(&plaintext);
    GeneratedKey {
        plaintext,
        prefix,
        hash,
    }
}

fn random_base62(len: usize) -> String {
    let mut rng = OsRng;
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        rng.fill_bytes(&mut buf);
        for &byte in buf.iter() {
            // 248 = 62 * 4: the largest multiple of 62 under 256. Discarding the rest
            // keeps the distribution uniform.
            if byte < 248 {
                out.push(BASE62[(byte % 62) as usize] as char);
                if out.len() == len {
                    break;
                }
            }
        }
    }
    out
}

/// SHA-256 hex digest of a token. The stored form of every credential we issue.
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Constant-time comparison of two hex digests.
///
/// Used when a candidate hash is compared against a stored one. A byte-by-byte `==`
/// leaks, through timing, how many leading characters matched.
pub fn secure_compare(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// True when `candidate` has the shape of an Aegis API key.
/// A cheap syntactic gate before any lookup, so malformed input never reaches the store.
pub fn looks_like_api_key(candidate: &str) -> bool {
    candidate.len() == API_KEY_PREFIX.len() + API_KEY_RANDOM_LEN
        && candidate.starts_with(API_KEY_PREFIX)
        && candidate[API_KEY_PREFIX.len()..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric())
}

// ---------------------------------------------------------------------------
// Symmetric encryption for BYOK provider credentials
// ---------------------------------------------------------------------------

/// Encrypt `plaintext` with AES-256-GCM under `key`.
///
/// Output layout is `nonce || ciphertext || tag`. The nonce is random per call — reusing
/// a nonce under the same key breaks GCM catastrophically, so it is generated here and
/// never supplied by a caller.
pub fn encrypt(key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));

    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| AegisError::Crypto)?;

    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt a blob produced by [`encrypt`].
///
/// Returns [`AegisError::Crypto`] for every failure mode — wrong key, truncated input,
/// tampered ciphertext — without distinguishing them. Which one it was is not something
/// a caller needs to know, and telling them turns the error into an oracle.
pub fn decrypt(key: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() <= NONCE_LEN {
        return Err(AegisError::Crypto);
    }
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let (nonce_bytes, ciphertext) = blob.split_at(NONCE_LEN);
    cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| AegisError::Crypto)
}

/// Encrypt a UTF-8 string, returning base64 for JSON transport.
pub fn encrypt_string(key: &[u8; 32], plaintext: &str) -> Result<String> {
    Ok(base64::engine::general_purpose::STANDARD.encode(encrypt(key, plaintext.as_bytes())?))
}

/// Decrypt a base64 blob back into a string.
pub fn decrypt_string(key: &[u8; 32], encoded: &str) -> Result<String> {
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| AegisError::Crypto)?;
    String::from_utf8(decrypt(key, &blob)?).map_err(|_| AegisError::Crypto)
}

/// Derive a per-tenant encryption key from the master key and an organisation id
/// (HKDF-SHA256, Part 9 item 2 / Phase 6).
///
/// Deterministic, so no derived key is ever stored, and org-scoped, so compromising one
/// tenant's derived key reveals nothing about another's.
pub fn derive_tenant_key(master_key: &[u8; 32], org_id: &str) -> [u8; 32] {
    let hk = hkdf::Hkdf::<Sha256>::new(Some(b"aegis-tenant-key-v1"), master_key);
    let mut derived = [0u8; 32];
    // `expand` only fails for absurd output lengths; 32 bytes is always valid.
    let _ = hk.expand(org_id.as_bytes(), &mut derived);
    derived
}

/// Derive a per-*user* encryption key, for secrets that belong to an account rather than
/// an organisation.
///
/// A TOTP secret is exactly this shape: a user can belong to several organisations, so
/// encrypting it under [`derive_tenant_key`] would either tie it to one organisation
/// arbitrarily or require re-encrypting it per membership. A distinct HKDF `info` string
/// (`"aegis-user-key-v1"` vs. `"aegis-tenant-key-v1"`) keeps the two derivation spaces
/// disjoint under the same master key, so a leaked user key reveals nothing about any
/// tenant key and vice versa.
pub fn derive_user_key(master_key: &[u8; 32], user_id: &str) -> [u8; 32] {
    let hk = hkdf::Hkdf::<Sha256>::new(Some(b"aegis-user-key-v1"), master_key);
    let mut derived = [0u8; 32];
    let _ = hk.expand(user_id.as_bytes(), &mut derived);
    derived
}

// ---------------------------------------------------------------------------
// Master-key rotation (audit A-039)
// ---------------------------------------------------------------------------

/// What a stored ciphertext's AES key is: the master key itself, or one of the two HKDF
/// families derived from it.
///
/// Every encrypted column in the database is exactly one of these, which is what lets a
/// single keyring decrypt all of them and lets `key_rotation` re-encrypt all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyScope<'s> {
    /// The master key itself: BYOK provider credentials, SSO client secrets, and API-key
    /// copies written before migration 0025.
    Global,
    /// [`derive_tenant_key`] for this organisation id (its UUID string): durable cache
    /// entries, captured content, and API-key copies since migration 0025.
    Tenant(&'s str),
    /// [`derive_user_key`] for this user id (its UUID string): TOTP secrets.
    User(&'s str),
}

impl KeyScope<'_> {
    /// The AES key this scope uses under one particular master key.
    fn key_under(self, master_key: &[u8; 32]) -> [u8; 32] {
        match self {
            KeyScope::Global => *master_key,
            KeyScope::Tenant(org_id) => derive_tenant_key(master_key, org_id),
            KeyScope::User(user_id) => derive_user_key(master_key, user_id),
        }
    }
}

/// Which of the configured master keys opened a ciphertext.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyGeneration {
    /// `AEGIS_MASTER_KEY`: the row needs nothing.
    Current,
    /// One of `AEGIS_MASTER_KEY_PREVIOUS`: the row still has to be re-encrypted.
    Previous,
}

/// The master keys this process holds: the current one, which is the only key anything
/// is ever encrypted under, and any previous ones, which are only ever tried to decrypt.
///
/// This is what makes the master key rotatable (audit A-039). Before it, every ciphertext
/// was bound to the one key in `AEGIS_MASTER_KEY`, so replacing a leaked key (A-003) meant
/// every stored credential stopped decrypting at once. Now the new key goes in
/// `AEGIS_MASTER_KEY`, the old one in `AEGIS_MASTER_KEY_PREVIOUS`, every read keeps
/// working, and `aegis-gateway rotate-master-key --apply` re-encrypts the stored rows
/// until the old key can be dropped (`docs/runbooks/master-key-rotation.md`).
///
/// Trying a wrong key is safe because AES-GCM authenticates: a ciphertext opens under
/// the key that sealed it or not at all, never as garbage. The current key goes first,
/// so a deployment that is not mid-rotation pays nothing extra.
///
/// Borrowed and `Copy`: it is a view onto keys that live in [`crate::config::Config`]
/// for the life of the process, so passing it around copies two pointers, never the keys.
#[derive(Clone, Copy)]
pub struct MasterKeys<'a> {
    current: &'a [u8; 32],
    previous: &'a [[u8; 32]],
}

impl std::fmt::Debug for MasterKeys<'_> {
    /// Key material never reaches a log line, even through a stray `{:?}`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MasterKeys")
            .field("current", &"<redacted>")
            .field("previous", &self.previous.len())
            .finish()
    }
}

impl<'a> MasterKeys<'a> {
    /// A current key plus decrypt-only previous keys, tried in the order given.
    pub fn new(current: &'a [u8; 32], previous: &'a [[u8; 32]]) -> MasterKeys<'a> {
        MasterKeys { current, previous }
    }

    /// Just one key, with nothing to fall back to. What a deployment that has never
    /// rotated looks like, and what a test wants when it asks "does this row decrypt
    /// under this key alone?".
    pub fn single(current: &'a [u8; 32]) -> MasterKeys<'a> {
        MasterKeys {
            current,
            previous: &[],
        }
    }

    /// How many decrypt-only keys are configured.
    pub fn previous_count(&self) -> usize {
        self.previous.len()
    }

    /// Encrypt under the **current** master key. There is no way to encrypt under a
    /// previous one: a rotation only ever moves data forward.
    pub fn encrypt(&self, scope: KeyScope<'_>, plaintext: &[u8]) -> Result<Vec<u8>> {
        encrypt(&scope.key_under(self.current), plaintext)
    }

    /// Decrypt with the current key, then each previous key in turn.
    ///
    /// The same opaque [`AegisError::Crypto`] as [`decrypt`] when none opens it: which
    /// keys were tried is not something a caller needs, and saying so would be an oracle.
    pub fn decrypt(&self, scope: KeyScope<'_>, blob: &[u8]) -> Result<Vec<u8>> {
        self.decrypt_with_generation(scope, blob)
            .map(|(plaintext, _)| plaintext)
    }

    /// [`MasterKeys::decrypt`], also saying which key opened the blob — the question the
    /// rotation tool asks of every row, since a row the current key opens is already done.
    pub fn decrypt_with_generation(
        &self,
        scope: KeyScope<'_>,
        blob: &[u8],
    ) -> Result<(Vec<u8>, KeyGeneration)> {
        if let Ok(plaintext) = decrypt(&scope.key_under(self.current), blob) {
            return Ok((plaintext, KeyGeneration::Current));
        }
        self.previous
            .iter()
            .find_map(|previous| decrypt(&scope.key_under(previous), blob).ok())
            .map(|plaintext| (plaintext, KeyGeneration::Previous))
            .ok_or(AegisError::Crypto)
    }
}

// ---------------------------------------------------------------------------
// Password hashing
// ---------------------------------------------------------------------------

/// Hash a password with argon2id and a random salt.
pub fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| AegisError::Crypto)
}

/// Verify a password against a stored argon2id hash.
///
/// Returns `false` rather than an error for a malformed stored hash: a corrupt row must
/// not become a login bypass, and it must not distinguish itself from a wrong password.
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    match PasswordHash::new(stored_hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn api_keys_have_the_specified_shape() {
        let key = generate_api_key();
        assert!(key.plaintext.starts_with(API_KEY_PREFIX));
        assert_eq!(
            key.plaintext.len(),
            API_KEY_PREFIX.len() + API_KEY_RANDOM_LEN
        );
        assert_eq!(key.prefix.len(), KEY_PREFIX_DISPLAY_LEN);
        assert!(key.plaintext.starts_with(&key.prefix));
        assert_eq!(key.hash.len(), 64, "sha256 hex is 64 characters");
        assert!(looks_like_api_key(&key.plaintext));
    }

    #[test]
    fn api_keys_are_unique_across_many_generations() {
        let keys: HashSet<String> = (0..2_000).map(|_| generate_api_key().plaintext).collect();
        assert_eq!(keys.len(), 2_000, "CSPRNG produced a collision");
    }

    #[test]
    fn base62_alphabet_is_used_uniformly() {
        // Rejection sampling should keep every character roughly equally likely. With
        // 62_000 samples the expected count per character is 1000; a modulo-bias bug
        // skews the first four characters by ~6%, far outside this tolerance.
        let mut counts = [0usize; 62];
        let sample = random_base62(62_000);
        for ch in sample.chars() {
            let idx = BASE62
                .iter()
                .position(|&b| b as char == ch)
                .expect("in alphabet");
            counts[idx] += 1;
        }
        let min = *counts.iter().min().unwrap();
        let max = *counts.iter().max().unwrap();
        assert!(max - min < 250, "distribution skewed: min={min} max={max}");
    }

    #[test]
    fn session_tokens_are_distinguishable_from_api_keys() {
        let session = generate_session_token();
        assert!(session.plaintext.starts_with(SESSION_TOKEN_PREFIX));
        assert!(
            !looks_like_api_key(&session.plaintext),
            "a session token must never pass as an API key"
        );
    }

    #[test]
    fn key_shape_validation_rejects_junk() {
        assert!(!looks_like_api_key(""));
        assert!(!looks_like_api_key("aegis_sk_"));
        assert!(!looks_like_api_key("sk-openai-style-key"));
        assert!(!looks_like_api_key(&format!(
            "{API_KEY_PREFIX}{}",
            "a".repeat(10)
        )));
        // Right length, wrong characters.
        assert!(!looks_like_api_key(&format!(
            "{API_KEY_PREFIX}{}",
            "-".repeat(43)
        )));
    }

    #[test]
    fn hashing_is_deterministic_and_one_way() {
        let key = generate_api_key();
        assert_eq!(hash_token(&key.plaintext), key.hash);
        assert_ne!(key.hash, key.plaintext);
        assert!(!key.hash.contains(&key.plaintext[9..20]));
    }

    #[test]
    fn secure_compare_matches_equality_semantics() {
        assert!(secure_compare("abc", "abc"));
        assert!(!secure_compare("abc", "abd"));
        assert!(!secure_compare("abc", "abcd"));
        assert!(secure_compare("", ""));
    }

    #[test]
    fn encryption_round_trips() {
        let key = [42u8; 32];
        let secret = "sk-proj-a-real-looking-openai-key-000111222";
        let blob = encrypt(&key, secret.as_bytes()).unwrap();
        assert_eq!(decrypt(&key, &blob).unwrap(), secret.as_bytes());
    }

    #[test]
    fn ciphertext_never_contains_the_plaintext() {
        let key = [42u8; 32];
        let secret = "sk-proj-supersecretvalue";
        let blob = encrypt(&key, secret.as_bytes()).unwrap();
        let haystack = String::from_utf8_lossy(&blob);
        assert!(!haystack.contains("supersecret"));
    }

    #[test]
    fn each_encryption_uses_a_fresh_nonce() {
        // Identical plaintext must produce different ciphertext. Equal outputs would mean
        // a fixed nonce, which breaks GCM completely.
        let key = [42u8; 32];
        let a = encrypt(&key, b"same input").unwrap();
        let b = encrypt(&key, b"same input").unwrap();
        assert_ne!(a, b);
        assert_ne!(a[..NONCE_LEN], b[..NONCE_LEN]);
    }

    #[test]
    fn decryption_fails_with_the_wrong_key() {
        let blob = encrypt(&[1u8; 32], b"secret").unwrap();
        assert!(decrypt(&[2u8; 32], &blob).is_err());
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        // GCM authenticates: flipping any byte must fail rather than yield garbage.
        let key = [42u8; 32];
        let mut blob = encrypt(&key, b"provider credential").unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 0x01;
        assert!(decrypt(&key, &blob).is_err());

        let mut nonce_tampered = encrypt(&key, b"provider credential").unwrap();
        nonce_tampered[0] ^= 0x01;
        assert!(decrypt(&key, &nonce_tampered).is_err());
    }

    #[test]
    fn truncated_blobs_are_rejected_without_panicking() {
        let key = [42u8; 32];
        assert!(decrypt(&key, b"").is_err());
        assert!(decrypt(&key, &[0u8; NONCE_LEN]).is_err());
        assert!(decrypt(&key, &[0u8; NONCE_LEN - 1]).is_err());
    }

    #[test]
    fn string_helpers_round_trip_through_base64() {
        let key = [7u8; 32];
        let encoded = encrypt_string(&key, "sk-ant-api03-value").unwrap();
        assert!(!encoded.contains("sk-ant"));
        assert_eq!(
            decrypt_string(&key, &encoded).unwrap(),
            "sk-ant-api03-value"
        );
        assert!(decrypt_string(&key, "not-base64!!").is_err());
    }

    #[test]
    fn tenant_keys_are_deterministic_and_isolated() {
        let master = [9u8; 32];
        let org_a = "11111111-1111-1111-1111-111111111111";
        let org_b = "22222222-2222-2222-2222-222222222222";

        assert_eq!(
            derive_tenant_key(&master, org_a),
            derive_tenant_key(&master, org_a)
        );
        assert_ne!(
            derive_tenant_key(&master, org_a),
            derive_tenant_key(&master, org_b)
        );
        assert_ne!(derive_tenant_key(&master, org_a), master);
    }

    #[test]
    fn tenant_key_cannot_decrypt_another_tenants_data() {
        // The property that makes per-tenant keys worth having.
        let master = [9u8; 32];
        let key_a = derive_tenant_key(&master, "org-a");
        let key_b = derive_tenant_key(&master, "org-b");
        let blob = encrypt(&key_a, b"org a private prompt").unwrap();
        assert!(decrypt(&key_b, &blob).is_err());
    }

    #[test]
    fn keyring_encrypts_under_the_current_key_only() {
        let current = [1u8; 32];
        let previous = [[2u8; 32]];
        let keys = MasterKeys::new(&current, &previous);

        let blob = keys.encrypt(KeyScope::Global, b"provider key").unwrap();
        // Readable by the current key alone, and not by the previous key: a rotation can
        // only ever move data forward.
        assert_eq!(decrypt(&current, &blob).unwrap(), b"provider key");
        assert!(decrypt(&previous[0], &blob).is_err());
    }

    #[test]
    fn keyring_decrypts_rows_written_under_a_previous_key() {
        let old = [2u8; 32];
        let new = [1u8; 32];
        let previous = [old];
        let blob = encrypt(&old, b"provider key").unwrap();

        // The new key alone cannot read it — this is what broke every stored credential
        // when a master key was replaced before the keyring existed.
        assert!(MasterKeys::single(&new)
            .decrypt(KeyScope::Global, &blob)
            .is_err());

        let keys = MasterKeys::new(&new, &previous);
        assert_eq!(
            keys.decrypt(KeyScope::Global, &blob).unwrap(),
            b"provider key"
        );
        assert_eq!(
            keys.decrypt_with_generation(KeyScope::Global, &blob)
                .unwrap()
                .1,
            KeyGeneration::Previous
        );

        let fresh = keys.encrypt(KeyScope::Global, b"provider key").unwrap();
        assert_eq!(
            keys.decrypt_with_generation(KeyScope::Global, &fresh)
                .unwrap()
                .1,
            KeyGeneration::Current
        );
    }

    #[test]
    fn keyring_derives_tenant_and_user_keys_from_every_candidate() {
        let old = [2u8; 32];
        let new = [1u8; 32];
        let previous = [old];
        let keys = MasterKeys::new(&new, &previous);
        let org = "11111111-1111-1111-1111-111111111111";
        let user = "22222222-2222-2222-2222-222222222222";

        let tenant_blob = encrypt(&derive_tenant_key(&old, org), b"cached answer").unwrap();
        let user_blob = encrypt(&derive_user_key(&old, user), b"totp secret").unwrap();
        assert_eq!(
            keys.decrypt(KeyScope::Tenant(org), &tenant_blob).unwrap(),
            b"cached answer"
        );
        assert_eq!(
            keys.decrypt(KeyScope::User(user), &user_blob).unwrap(),
            b"totp secret"
        );

        // The scope still isolates: another tenant's derivation, the raw master key, or
        // the user family never opens a tenant ciphertext.
        assert!(keys
            .decrypt(
                KeyScope::Tenant("33333333-3333-3333-3333-333333333333"),
                &tenant_blob
            )
            .is_err());
        assert!(keys.decrypt(KeyScope::Global, &tenant_blob).is_err());
        assert!(keys.decrypt(KeyScope::User(org), &tenant_blob).is_err());
    }

    #[test]
    fn keyring_rejects_ciphertext_no_configured_key_wrote() {
        let keys = MasterKeys::new(&[1u8; 32], &[[2u8; 32], [3u8; 32]]);
        let foreign = encrypt(&[4u8; 32], b"secret").unwrap();
        assert!(matches!(
            keys.decrypt(KeyScope::Global, &foreign),
            Err(AegisError::Crypto)
        ));
        assert!(keys.decrypt(KeyScope::Global, b"").is_err());
    }

    #[test]
    fn keyring_debug_output_never_contains_key_material() {
        let current = [0xABu8; 32];
        let previous = [[0xCDu8; 32]];
        let printed = format!("{:?}", MasterKeys::new(&current, &previous));
        assert!(printed.contains("redacted"), "{printed}");
        assert!(!printed.contains("171"), "{printed}"); // 0xAB
        assert!(!printed.contains("205"), "{printed}"); // 0xCD
        assert!(!printed.to_lowercase().contains("ab, ab"), "{printed}");
    }

    #[test]
    fn password_hashing_round_trips() {
        let hash = hash_password("correct horse battery staple").unwrap();
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong password", &hash));
    }

    #[test]
    fn password_hashes_are_salted() {
        let a = hash_password("same password").unwrap();
        let b = hash_password("same password").unwrap();
        assert_ne!(a, b, "identical hashes mean the salt is not random");
        assert!(verify_password("same password", &a));
        assert!(verify_password("same password", &b));
    }

    #[test]
    fn password_hash_is_argon2id() {
        let hash = hash_password("x").unwrap();
        assert!(
            hash.starts_with("$argon2id$"),
            "unexpected algorithm: {hash}"
        );
    }

    #[test]
    fn corrupt_stored_hash_denies_access_rather_than_granting_it() {
        assert!(!verify_password("anything", ""));
        assert!(!verify_password("anything", "not-a-hash"));
        assert!(!verify_password("anything", "$argon2id$garbage"));
    }

    /// `scripts/seed.sql`'s hardcoded hash for `dev@aegis.local` must actually verify
    /// against the password its own comment says it is.
    ///
    /// It didn't, for as long as the file existed: the literal had the correct shape
    /// (`$argon2id$v=19$m=...$salt$hash`, valid base64, right length) but was hand-typed
    /// rather than produced by ever actually calling `hash_password`, so it was fabricated
    /// text that merely looked like a real hash — `dev@aegis.local` had never been able to
    /// log in with the password its own seed file documented. No test read the SQL file at
    /// all, so nothing caught it until a real login attempt against a real database did,
    /// this session. This test is what should have existed from the start: read the exact
    /// same file a human would edit, extract the exact same hash a real login checks
    /// against, and assert the promise the comment makes actually holds.
    #[test]
    fn seed_sql_dev_account_hash_verifies_against_its_documented_password() {
        let seed_sql_path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/seed.sql");
        let seed_sql = std::fs::read_to_string(&seed_sql_path)
            .unwrap_or_else(|e| panic!("could not read {}: {e}", seed_sql_path.display()));

        // Find the hash by its own unmistakable shape, anchored to the start of a SQL
        // string literal (`'$argon2id$`) rather than a bare `$argon2id$` — a comment
        // above this exact INSERT used to illustrate the hash's shape as prose
        // (`($argon2id$v=19$m=...$salt$hash)`) and a bare search matched *that* first,
        // extracting eleven characters of English instead of a hash. Anchoring on the
        // opening quote is what a real SQL string literal always has and free-form
        // comment prose never does.
        let insert_start = seed_sql
            .find("'dev@aegis.local'")
            .expect("seed.sql no longer seeds dev@aegis.local at all");
        let after_email = &seed_sql[insert_start..];
        let hash_start = after_email
            .find("'$argon2id$")
            .expect("no quoted $argon2id$ hash literal found after dev@aegis.local in seed.sql")
            + 1; // past the opening quote itself
        let hash_region = &after_email[hash_start..];
        let hash_end = hash_region
            .find('\'')
            .expect("the $argon2id$ hash literal in seed.sql is not closed by a following quote");
        let hash = &hash_region[..hash_end];

        assert!(
            verify_password("aegis-development-password", hash),
            "scripts/seed.sql's hash for dev@aegis.local does not verify against \
             \"aegis-development-password\" — the documented dev login is broken. \
             Regenerate it with crypto::hash_password(\"aegis-development-password\"), \
             never hand-write one."
        );
    }

    /// D-022 / FA-021: `scripts/seed.sql` creates a platform admin whose password, and an API
    /// key whose plaintext, are printed in the file and readable on every remote. The deploy
    /// runbooks had operators run it after the gateway's startup migrations, so migration 0030
    /// (which revokes the key and disables the account) had already run and the published
    /// admin came back, for good, on every fresh server. Everything that creates an account,
    /// an organisation, a membership or a key must
    /// therefore sit inside the `\if :{?i_am_local_dev}` guard, behind the explicit `= 'yes'`
    /// confirmation (and the database-name check), so that a run on a server writes none of
    /// it: without the flag the script refuses to run.
    #[test]
    fn seed_sql_creates_credentials_only_behind_the_local_dev_guard() {
        let seed_sql_path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/seed.sql");
        let seed_sql = std::fs::read_to_string(&seed_sql_path)
            .unwrap_or_else(|e| panic!("could not read {}: {e}", seed_sql_path.display()));

        // Comments are prose and may name the account; only statements and psql
        // meta-commands decide what a run creates.
        let code: Vec<&str> = seed_sql
            .lines()
            .map(|line| line.split("--").next().unwrap_or("").trim())
            .collect();
        let opens: Vec<usize> = (0..code.len())
            .filter(|&i| code[i].starts_with("\\if"))
            .collect();
        assert_eq!(
            opens.len(),
            1,
            "seed.sql must have exactly one \\if block, the local-dev guard"
        );
        let open = opens[0];
        assert_eq!(
            code[open], "\\if :{?i_am_local_dev}",
            "the guard tests the local-dev flag"
        );
        let close = (open + 1..code.len())
            .find(|&i| code[i] == "\\else" || code[i] == "\\endif")
            .expect("the local-dev guard is never closed");
        assert!(
            code[close..].contains(&"\\endif"),
            "the local-dev guard has no \\endif"
        );

        let normalise = |lines: &[&str]| {
            lines
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };
        let guarded = normalise(&code[open + 1..close]);
        let outside = normalise(&[&code[..open], &code[close..]].concat());

        assert!(
            guarded.contains(":'i_am_local_dev' = 'yes'"),
            "the guard must require -v i_am_local_dev=yes, not merely a defined variable"
        );
        assert!(
            guarded.contains("insert into users"),
            "the development account is created inside the guard"
        );
        for created_only_locally in [
            "insert into users",
            "insert into organizations",
            "insert into org_memberships",
            "insert into api_keys",
            "is_admin",
            "password_hash",
            "$argon2id$",
            "aegis_sk_",
            "dev@aegis.local",
        ] {
            assert!(
                !outside.contains(created_only_locally),
                "scripts/seed.sql has `{created_only_locally}` outside the local-dev guard: \
                 a server run would create a credential published in this repository"
            );
        }
    }

    /// D-022 / FA-021: the office-server runbook printed the seed admin's password and a seed
    /// key and told operators to log in with them, which is how a published platform-admin
    /// login reached a real server. Runbooks are what operators copy from, so none may carry
    /// the development password or anything shaped like a full key (a short `aegis_sk_...`
    /// prefix illustration is fine).
    #[test]
    fn no_runbook_prints_a_published_seed_credential() {
        let runbooks = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/runbooks");
        let entries = std::fs::read_dir(&runbooks)
            .unwrap_or_else(|e| panic!("could not read {}: {e}", runbooks.display()));
        let mut checked = 0;
        for entry in entries {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            checked += 1;
            assert!(
                !text.contains("aegis-development-password"),
                "{} prints the seed admin's published password",
                path.display()
            );
            for (at, _) in text.match_indices(API_KEY_PREFIX) {
                let body: String = text[at + API_KEY_PREFIX.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                assert!(
                    body.len() < 16,
                    "{} contains a full-length `{API_KEY_PREFIX}` key; use a placeholder",
                    path.display()
                );
            }
        }
        assert!(checked > 0, "no runbooks found in {}", runbooks.display());
    }
}
