//! API キーの暗号化。Java 版 `AppConfig` の `Encryptors.delux(password, salt)`（Spring Security 7）と
//! バイト単位で互換。
//!
//! - 鍵: PBKDF2WithHmacSHA1(password の UTF-8, salt=hex デコード, 1024 回, 256 bit)
//! - 暗号: AES-256-GCM, IV 16 バイト（乱数）, タグ 128 bit
//! - 出力: hex(小文字)( IV ‖ 暗号文 ‖ タグ )
//! - 入出力テキストは UTF-8

use aes_gcm::aead::consts::U16;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::aes::Aes256;
use aes_gcm::{AesGcm, Nonce};
use rand::RngCore;

type Aes256Gcm16 = AesGcm<Aes256, U16>;

const IV_LEN: usize = 16;
const ITERATIONS: u32 = 1024;

#[derive(Clone)]
pub struct TextEncryptor {
    cipher: Aes256Gcm16,
}

#[derive(Debug)]
pub struct CryptoError(pub String);

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TextEncryptor {
    /// `Encryptors.delux(password, salt)`。salt は 16 進文字列。
    pub fn delux(password: &str, salt_hex: &str) -> Result<Self, CryptoError> {
        let salt = hex::decode(salt_hex)
            .map_err(|e| CryptoError(format!("APP_ENCRYPTION_SALT は16進数文字列である必要があります: {e}")))?;
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), &salt, ITERATIONS, &mut key);
        let cipher = Aes256Gcm16::new_from_slice(&key).map_err(|e| CryptoError(e.to_string()))?;
        Ok(TextEncryptor { cipher })
    }

    pub fn encrypt(&self, text: &str) -> String {
        let mut iv = [0u8; IV_LEN];
        rand::thread_rng().fill_bytes(&mut iv);
        self.encrypt_with_iv(text, &iv)
    }

    fn encrypt_with_iv(&self, text: &str, iv: &[u8; IV_LEN]) -> String {
        let nonce = Nonce::<U16>::from_slice(iv);
        let ct = self
            .cipher
            .encrypt(nonce, text.as_bytes())
            .expect("AES-GCM encryption cannot fail for in-memory buffers");
        let mut out = Vec::with_capacity(IV_LEN + ct.len());
        out.extend_from_slice(iv);
        out.extend_from_slice(&ct);
        hex::encode(out)
    }

    pub fn decrypt(&self, encrypted_hex: &str) -> Result<String, CryptoError> {
        let bytes = hex::decode(encrypted_hex).map_err(|e| CryptoError(format!("hex decode failed: {e}")))?;
        if bytes.len() < IV_LEN {
            return Err(CryptoError("encrypted text too short".into()));
        }
        let (iv, ct) = bytes.split_at(IV_LEN);
        let nonce = Nonce::<U16>::from_slice(iv);
        let plain = self
            .cipher
            .decrypt(nonce, ct)
            .map_err(|_| CryptoError("Unable to decrypt (AES-GCM tag mismatch)".into()))?;
        String::from_utf8(plain).map_err(|e| CryptoError(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 以下の暗号文は Java で spring-security-crypto 7.0.0 の
    // `Encryptors.delux(password, salt).encrypt(text)` を実行して作ったもの。
    // （生成コードは MIGRATION.md「暗号互換テスト」を参照）

    #[test]
    fn decrypts_spring_ciphertext_default_key() {
        let enc = TextEncryptor::delux("dev-change-me-please", "5c0744940b5c369b").unwrap();
        assert_eq!(
            enc.decrypt("d1bcfcf7c4099747723974ab541a44743815181a55fd7f99e94ff9bc5506538a3c47c91ff062c13f92b8ae587334802b8f242670743245c8")
                .unwrap(),
            "sk-test-1234567890abcdef"
        );
        assert_eq!(
            enc.decrypt("074a6f73c435e93e469b63617e1382b0834e7801ab610a709d0512e150a5bc14232b02fb9b3b76e49f0eb5b88a63f2babfcc46")
                .unwrap(),
            "日本語キー🔑"
        );
        assert_eq!(
            enc.decrypt("77c5526d31a06ff3de47af1df9ea667bf11dc47a25292022d025b5e4df5ebeeb").unwrap(),
            ""
        );
    }

    #[test]
    fn decrypts_spring_ciphertext_custom_key() {
        let enc = TextEncryptor::delux("p@ssw0rd-本番", "deadbeefcafebabe0011223344556677").unwrap();
        assert_eq!(
            enc.decrypt("9a758feb6082c227b515ee8c8fef08c88514ebfc92e36b8e0ad4feab9cf33afd9131b5e26276ae305d219681")
                .unwrap(),
            "sk-or-v1-abc"
        );
    }

    #[test]
    fn roundtrip_and_format() {
        let enc = TextEncryptor::delux("dev-change-me-please", "5c0744940b5c369b").unwrap();
        let c = enc.encrypt("sk-abc");
        // IV16 + 平文6 + タグ16 = 38 バイト = 76 hex 文字（小文字）
        assert_eq!(c.len(), 76);
        assert!(c.chars().all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch)));
        assert_eq!(enc.decrypt(&c).unwrap(), "sk-abc");
        assert_ne!(enc.encrypt("sk-abc"), c, "IV は毎回ランダム");
    }

    #[test]
    fn wrong_key_fails() {
        let a = TextEncryptor::delux("a", "00").unwrap();
        let b = TextEncryptor::delux("b", "00").unwrap();
        assert!(b.decrypt(&a.encrypt("x")).is_err());
        assert!(a.decrypt("zz").is_err());
    }
}
