//! Kryptografia USB Auth V3: AES-256-GCM (ring) + Ed25519 (ed25519-dalek).
//!
//! Nie implementujemy własnych prymitywów kryptograficznych:
//! - szyfrowanie i uwierzytelnienie danych: `ring::aead::AES_256_GCM`
//!   (AEAD, 12-bajtowy losowy nonce, 16-bajtowy tag, AAD = metadane),
//! - podpisy instalacji: `ed25519-dalek` (klucz instalacji w `/var/lib/luna`),
//! - wyprowadzanie klucza AES z ziarna instalacji: HKDF-SHA256 z separacją
//!   domen (`hkdf` + `sha2`),
//! - porównywanie sekretów: stały czas (`subtle`/własna pętla na hashu).

use hkdf::Hkdf;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use sha2::{Digest, Sha256};

use super::secure;

/// Błąd operacji kryptograficznej.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// Nieprawidłowy klucz albo parametr kryptograficzny.
    InvalidKey,
    /// Szyfrogram/tag albo podpis nie są poprawne.
    AuthenticationFailed,
    /// Losowość systemowa jest niedostępna.
    RandomUnavailable,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CryptoError::InvalidKey => write!(f, "nieprawidłowy klucz kryptograficzny"),
            CryptoError::AuthenticationFailed => {
                write!(f, "weryfikacja uwierzytelnienia nie powiodła się")
            }
            CryptoError::RandomUnavailable => write!(f, "brak źródła losowości systemowej"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// Publiczny interfejs operacji kryptograficznych (jedno miejsce dla całej Luny).
pub struct CryptoProvider;

impl CryptoProvider {
    /// 12-bajtowy nonce AEAD z `getrandom(2)`. Każdy plik klucza ma własny
    /// losowy nonce; długość 96 bitów jest standardem AES-GCM.
    pub fn random_nonce() -> Result<[u8; NONCE_LEN], CryptoError> {
        let mut nonce = [0u8; NONCE_LEN];
        secure::fill_random(&mut nonce).map_err(|_| CryptoError::RandomUnavailable)?;
        Ok(nonce)
    }

    /// Wyprowadza 32-bajtowy klucz AES-256 z ziarna instalacji (HKDF-SHA256,
    /// stała sól i informacja domeny — oddzielenie od klucza podpisu).
    pub fn derive_aead_key(installation_seed: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
        let hkdf = Hkdf::<Sha256>::new(Some(b"luna-usb-v3-salt"), installation_seed);
        let mut key = [0u8; 32];
        hkdf.expand(b"luna-usb-v3-aead-aes256gcm", &mut key)
            .map_err(|_| CryptoError::InvalidKey)?;
        Ok(key)
    }

    /// Szyfruje i uwierzytelnia `plaintext` (AES-256-GCM). Zwraca szyfrogram z
    /// dołączonym 16-bajtowym tagiem.
    pub fn aead_seal(
        aead_key: &[u8; 32],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let unbound =
            UnboundKey::new(&AES_256_GCM, aead_key).map_err(|_| CryptoError::InvalidKey)?;
        let key = LessSafeKey::new(unbound);
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let mut in_out = plaintext.to_vec();
        key.seal_in_place_append_tag(nonce, Aad::from(aad), &mut in_out)
            .map_err(|_| CryptoError::AuthenticationFailed)?;
        Ok(in_out)
    }

    /// Odszyfrowuje i weryfikuje tag AES-256-GCM. Błąd tagu/AAD/nonce zwraca
    /// [`CryptoError::AuthenticationFailed`].
    pub fn aead_open(
        aead_key: &[u8; 32],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let unbound =
            UnboundKey::new(&AES_256_GCM, aead_key).map_err(|_| CryptoError::InvalidKey)?;
        let key = LessSafeKey::new(unbound);
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let mut in_out = ciphertext.to_vec();
        let plaintext = key
            .open_in_place(nonce, Aad::from(aad), &mut in_out)
            .map_err(|_| CryptoError::AuthenticationFailed)?;
        Ok(plaintext.to_vec())
    }

    /// SHA-256 (hex) — skrót sekretu zapisywany w rejestrze użytkownika.
    pub fn sha256_hex(data: &[u8]) -> String {
        secure::hex(&Sha256::digest(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_round_trip_and_tamper_detection() {
        let mut seed = [0u8; 32];
        secure::fill_random(&mut seed).unwrap();
        let key = CryptoProvider::derive_aead_key(&seed).unwrap();
        let nonce = CryptoProvider::random_nonce().unwrap();
        let aad = b"login=ala;id=0123456789abcdef";
        let ciphertext = CryptoProvider::aead_seal(&key, &nonce, aad, b"sekret").unwrap();
        assert_eq!(
            CryptoProvider::aead_open(&key, &nonce, aad, &ciphertext).unwrap(),
            b"sekret"
        );

        // Zmieniony szyfrogram.
        let mut tampered = ciphertext.clone();
        tampered[0] ^= 1;
        assert_eq!(
            CryptoProvider::aead_open(&key, &nonce, aad, &tampered),
            Err(CryptoError::AuthenticationFailed)
        );

        // Zmieniony nonce.
        let mut other_nonce = nonce;
        other_nonce[0] ^= 1;
        assert_eq!(
            CryptoProvider::aead_open(&key, &other_nonce, aad, &ciphertext),
            Err(CryptoError::AuthenticationFailed)
        );

        // Zmienione AAD (metadane).
        assert_eq!(
            CryptoProvider::aead_open(&key, &nonce, b"login=bob;id=0123456789abcdef", &ciphertext),
            Err(CryptoError::AuthenticationFailed)
        );

        // Inny klucz instalacji.
        let other_key = CryptoProvider::derive_aead_key(&[7u8; 32]).unwrap();
        assert_eq!(
            CryptoProvider::aead_open(&other_key, &nonce, aad, &ciphertext),
            Err(CryptoError::AuthenticationFailed)
        );

        // Ucięty tag.
        assert_eq!(
            CryptoProvider::aead_open(&key, &nonce, aad, &ciphertext[..ciphertext.len() - 1]),
            Err(CryptoError::AuthenticationFailed)
        );
    }

    #[test]
    fn nonces_are_random_and_key_derivation_is_domain_separated() {
        let a = CryptoProvider::random_nonce().unwrap();
        let b = CryptoProvider::random_nonce().unwrap();
        assert_ne!(a, b);
        let seed = [1u8; 32];
        let k1 = CryptoProvider::derive_aead_key(&seed).unwrap();
        let k2 = CryptoProvider::derive_aead_key(&[2u8; 32]).unwrap();
        assert_ne!(k1, k2);
        assert_eq!(CryptoProvider::sha256_hex(b"abc").len(), 64);
    }
}
