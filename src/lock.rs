// Master password and recovery key. When the user sets a master password, the saved
// connections (names, hosts, users, passwords, tokens) are sealed into connections.json and the
// OS credential store is no longer used.
//
// The connections are encrypted (AES-256-GCM) with a random data key. That key is stored twice,
// each copy encrypted ("wrapped") with a key derived from one secret:
// - the master password, through Argon2id, slow and memory-hungry so a stolen file cannot be
//   brute-forced cheaply;
// - the recovery key, 160 random bits shown to the user once, for a forgotten password.
// Changing the password rewraps the data key and leaves the recovery key valid; a new recovery
// key replaces the old wrap, so the old one stops working. Nothing that could open the file is
// kept anywhere else.

use std::fmt;

use aes_gcm::aead::{Aead, KeyInit, Nonce, Payload};
use aes_gcm::Aes256Gcm;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Shortest master password accepted.
pub const MIN_LEN: usize = 8;
const VERSION: u32 = 2;
// Bound to each ciphertext, so one blob never opens as another.
const AAD_DATA: &[u8] = b"tabula/connections/v2";
const AAD_PASSWORD: &[u8] = b"tabula/data-key/password";
const AAD_RECOVERY: &[u8] = b"tabula/data-key/recovery";

/// Argon2id cost. Stored next to each wrap so the cost can be raised later without breaking
/// files written today.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kdf {
    /// Memory in KiB.
    pub m: u32,
    /// Passes.
    pub t: u32,
    /// Lanes.
    pub p: u32,
}

impl Kdf {
    /// 64 MiB, 3 passes: a few hundred milliseconds on a laptop, once per unlock.
    pub const DEFAULT: Kdf = Kdf { m: 64 * 1024, t: 3, p: 1 };
    /// The recovery key is 160 random bits, not something a person chose: guessing it is hopeless
    /// whatever the cost, so it only needs the lightest setting.
    pub const RECOVERY: Kdf = Kdf { m: 8 * 1024, t: 1, p: 1 };

    /// A file someone edited must not make Tabula allocate gigabytes or spin for minutes.
    fn sane(&self) -> bool {
        (8 * 1024..=1024 * 1024).contains(&self.m) && (1..=16).contains(&self.t) && (1..=8).contains(&self.p)
    }
}

/// The data key, encrypted with a key derived from one secret.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wrap {
    pub kdf: Kdf,
    pub salt: String,
    pub nonce: String,
    pub key: String,
}

/// What connections.json holds in place of the connections while a master password is set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sealed {
    pub v: u32,
    pub password: Wrap,
    pub recovery: Wrap,
    pub nonce: String,
    pub data: String,
}

/// The open data key and the two wraps that go back into the file with it. The key is wiped
/// from memory when dropped.
#[derive(Clone)]
pub struct Vault {
    key: Zeroizing<[u8; 32]>,
    password: Wrap,
    recovery: Wrap,
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Vault(…)")
    }
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| format!("No secure random numbers available: {}", e))?;
    Ok(out)
}

fn decode(s: &str) -> Result<Vec<u8>, String> {
    B64.decode(s).map_err(|_| "The encrypted connections are damaged".to_string())
}

fn decode_n<const N: usize>(s: &str) -> Result<[u8; N], String> {
    decode(s)?.try_into().map_err(|_| "The encrypted connections are damaged".to_string())
}

fn cipher(key: &[u8; 32]) -> Aes256Gcm {
    Aes256Gcm::new_from_slice(key).expect("a 32-byte key")
}

fn encrypt(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Result<(String, String), String> {
    let nonce: [u8; 12] = random()?;
    let data = cipher(key)
        .encrypt(&Nonce::<Aes256Gcm>::from(nonce), Payload { msg: plain, aad })
        .map_err(|_| "Could not encrypt".to_string())?;
    Ok((B64.encode(nonce), B64.encode(data)))
}

/// A wrong secret and a modified file look the same, by design.
fn decrypt(key: &[u8; 32], aad: &[u8], nonce: &str, data: &str, wrong: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let nonce: [u8; 12] = decode_n(nonce)?;
    let data = decode(data)?;
    cipher(key)
        .decrypt(&Nonce::<Aes256Gcm>::from(nonce), Payload { msg: &data, aad })
        .map(Zeroizing::new)
        .map_err(|_| wrong.to_string())
}

/// Stretch a secret into a key-encryption key.
fn derive(secret: &str, kdf: Kdf, salt: &[u8; 16]) -> Result<Zeroizing<[u8; 32]>, String> {
    if !kdf.sane() {
        return Err("The saved key settings are out of range; the file may have been tampered with".into());
    }
    let params = argon2::Params::new(kdf.m, kdf.t, kdf.p, Some(32)).map_err(|e| e.to_string())?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    argon.hash_password_into(secret.as_bytes(), salt, &mut out[..]).map_err(|e| e.to_string())?;
    Ok(out)
}

fn wrap(secret: &str, kdf: Kdf, aad: &[u8], key: &[u8; 32]) -> Result<Wrap, String> {
    let salt: [u8; 16] = random()?;
    let kek = derive(secret, kdf, &salt)?;
    let (nonce, key) = encrypt(&kek, aad, key)?;
    Ok(Wrap { kdf, salt: B64.encode(salt), nonce, key })
}

fn unwrap(secret: &str, w: &Wrap, aad: &[u8], wrong: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let kek = derive(secret, w.kdf, &decode_n(&w.salt)?)?;
    let plain = decrypt(&kek, aad, &w.nonce, &w.key, wrong)?;
    let key: [u8; 32] = plain[..].try_into().map_err(|_| "The encrypted connections are damaged".to_string())?;
    Ok(Zeroizing::new(key))
}

const WRONG_PASSWORD: &str = "Wrong password";
const WRONG_RECOVERY: &str = "That recovery key does not match";

/// Recovery keys use RFC 4648 base32: no 0, 1 or 8, so nothing reads as a look-alike.
const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// A new recovery key: 160 random bits as 32 characters, in groups of four.
fn new_recovery_code() -> Result<Zeroizing<String>, String> {
    let bytes = Zeroizing::new(random::<20>()?);
    let mut code = Zeroizing::new(String::with_capacity(39));
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in bytes.iter() {
        acc = (acc << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            if !code.is_empty() && code.len() % 5 == 4 {
                code.push('-');
            }
            code.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
    }
    Ok(code)
}

/// The recovery key as typed, in the form it was derived from: case, spaces and dashes do not
/// matter, and the digits people mistake for letters are read as those letters.
pub fn normalize_code(typed: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::new());
    for c in typed.chars().filter(|c| c.is_ascii_alphanumeric()) {
        out.push(match c.to_ascii_uppercase() {
            '0' => 'O',
            '1' => 'I',
            '8' => 'B',
            c => c,
        });
    }
    out
}

/// A first master password: a fresh data key, and a recovery key to show the user once.
pub fn create(password: &str) -> Result<(Vault, Zeroizing<String>), String> {
    create_with(password, Kdf::DEFAULT)
}

pub(crate) fn create_with(password: &str, kdf: Kdf) -> Result<(Vault, Zeroizing<String>), String> {
    let key = Zeroizing::new(random::<32>()?);
    let code = new_recovery_code()?;
    let vault = Vault {
        password: wrap(password, kdf, AAD_PASSWORD, &key)?,
        recovery: wrap(&normalize_code(&code), Kdf::RECOVERY, AAD_RECOVERY, &key)?,
        key,
    };
    Ok((vault, code))
}

impl Vault {
    /// Fails with "Wrong password" unless `password` is the current one.
    pub fn check_password(&self, password: &str) -> Result<(), String> {
        unwrap(password, &self.password, AAD_PASSWORD, WRONG_PASSWORD).map(|_| ())
    }

    /// The same data and recovery key under a new password.
    pub fn with_password(&self, password: &str) -> Result<Vault, String> {
        Ok(Vault { password: wrap(password, Kdf::DEFAULT, AAD_PASSWORD, &self.key)?, ..self.clone() })
    }

    #[cfg(test)]
    fn with_password_cost(&self, password: &str, kdf: Kdf) -> Result<Vault, String> {
        Ok(Vault { password: wrap(password, kdf, AAD_PASSWORD, &self.key)?, ..self.clone() })
    }

    /// A new recovery key; the old one stops opening the file once this is saved.
    pub fn with_new_recovery(&self) -> Result<(Vault, Zeroizing<String>), String> {
        let code = new_recovery_code()?;
        let recovery = wrap(&normalize_code(&code), Kdf::RECOVERY, AAD_RECOVERY, &self.key)?;
        Ok((Vault { recovery, ..self.clone() }, code))
    }

    pub fn seal(&self, plain: &[u8]) -> Result<Sealed, String> {
        let (nonce, data) = encrypt(&self.key, AAD_DATA, plain)?;
        Ok(Sealed { v: VERSION, password: self.password.clone(), recovery: self.recovery.clone(), nonce, data })
    }

    pub fn open(&self, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>, String> {
        decrypt(&self.key, AAD_DATA, &sealed.nonce, &sealed.data, "The encrypted connections are damaged")
    }
}

fn check_version(sealed: &Sealed) -> Result<(), String> {
    if sealed.v != VERSION {
        return Err(format!("This file was written by another version of Tabula (format {})", sealed.v));
    }
    Ok(())
}

/// Open the data key of `sealed` with the master password.
pub fn open_with_password(sealed: &Sealed, password: &str) -> Result<Vault, String> {
    check_version(sealed)?;
    let key = unwrap(password, &sealed.password, AAD_PASSWORD, WRONG_PASSWORD)?;
    Ok(Vault { key, password: sealed.password.clone(), recovery: sealed.recovery.clone() })
}

/// Open the data key of `sealed` with the recovery key, as typed.
pub fn open_with_recovery(sealed: &Sealed, code: &str) -> Result<Vault, String> {
    check_version(sealed)?;
    let key = unwrap(&normalize_code(code), &sealed.recovery, AAD_RECOVERY, WRONG_RECOVERY)?;
    Ok(Vault { key, password: sealed.password.clone(), recovery: sealed.recovery.clone() })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // The real cost takes a while in a debug build; the tests use the smallest sane one.
    pub(crate) const QUICK: Kdf = Kdf { m: 8 * 1024, t: 1, p: 1 };

    #[test]
    fn password_and_recovery_key_both_open_the_data() {
        let (vault, code) = create_with("correct horse", QUICK).unwrap();
        let sealed = vault.seal(b"[1,2,3]").unwrap();
        assert!(!sealed.data.contains("1,2,3"));
        let by_password = open_with_password(&sealed, "correct horse").unwrap();
        assert_eq!(&by_password.open(&sealed).unwrap()[..], b"[1,2,3]");
        let by_code = open_with_recovery(&sealed, &code).unwrap();
        assert_eq!(&by_code.open(&sealed).unwrap()[..], b"[1,2,3]");
    }

    #[test]
    fn wrong_secrets_and_tampering_fail() {
        let (vault, _) = create_with("correct horse", QUICK).unwrap();
        let sealed = vault.seal(b"secret list").unwrap();
        assert_eq!(open_with_password(&sealed, "battery staple").unwrap_err(), WRONG_PASSWORD);
        assert_eq!(open_with_recovery(&sealed, "AAAA-AAAA").unwrap_err(), WRONG_RECOVERY);
        assert!(vault.check_password("battery staple").is_err());
        assert!(vault.check_password("correct horse").is_ok());

        let mut bytes = B64.decode(&sealed.data).unwrap();
        bytes[0] ^= 1;
        let tampered = Sealed { data: B64.encode(bytes), ..sealed.clone() };
        assert!(vault.open(&tampered).is_err());
    }

    #[test]
    fn changing_the_password_keeps_the_recovery_key() {
        let (vault, code) = create_with("old password", QUICK).unwrap();
        let changed = vault.with_password_cost("new password", QUICK).unwrap();
        let sealed = changed.seal(b"x").unwrap();
        assert!(open_with_password(&sealed, "old password").is_err());
        assert!(open_with_password(&sealed, "new password").is_ok());
        assert!(open_with_recovery(&sealed, &code).is_ok());
    }

    #[test]
    fn a_new_recovery_key_retires_the_old_one() {
        let (vault, old) = create_with("pw-pw-pw-pw", QUICK).unwrap();
        let (vault, new) = vault.with_new_recovery().unwrap();
        assert_ne!(old, new);
        let sealed = vault.seal(b"x").unwrap();
        assert!(open_with_recovery(&sealed, &old).is_err());
        assert!(open_with_recovery(&sealed, &new).is_ok());
        assert!(open_with_password(&sealed, "pw-pw-pw-pw").is_ok());
    }

    #[test]
    fn recovery_keys_look_right_and_forgive_typing() {
        let code = new_recovery_code().unwrap();
        assert_eq!(code.len(), 39);
        assert_eq!(code.split('-').count(), 8);
        assert!(code.chars().all(|c| c == '-' || ALPHABET.contains(&(c as u8))));
        let typed = code.to_lowercase().replace('-', " ").replace('O', "0").replace('o', "0");
        assert_eq!(normalize_code(&typed), normalize_code(&code));
        assert_ne!(new_recovery_code().unwrap(), code);
    }

    #[test]
    fn every_seal_uses_a_new_nonce() {
        let (vault, _) = create_with("correct horse", QUICK).unwrap();
        assert_ne!(vault.seal(b"x").unwrap().nonce, vault.seal(b"x").unwrap().nonce);
    }

    #[test]
    fn absurd_costs_are_refused() {
        assert!(derive("pw", Kdf { m: u32::MAX, t: 1, p: 1 }, &[0; 16]).is_err());
    }
}
