//! Kalshi request authentication.
//!
//! Official Kalshi API-key auth signs `"{timestamp_ms}{METHOD}{path_without_query}"`
//! using RSA-PSS with SHA-256 (salt length = digest length) and sends the base64
//! signature in `KALSHI-ACCESS-SIGNATURE` alongside `KALSHI-ACCESS-KEY` and
//! `KALSHI-ACCESS-TIMESTAMP`. Both PKCS#1 (`BEGIN RSA PRIVATE KEY`) and PKCS#8
//! (`BEGIN PRIVATE KEY`) PEM private keys are accepted.

use base64::Engine as _;
use rand::thread_rng;
use rsa::RsaPrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::pss::BlindedSigningKey;
use rsa::signature::{RandomizedSigner as _, SignatureEncoding as _};
use sha2::Sha256;

/// A loaded key pair, reusable across requests. Cheap to clone.
#[derive(Clone)]
pub struct RequestSigner {
    key_id: String,
    key: RsaPrivateKey,
}

impl std::fmt::Debug for RequestSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key material must never reach a log line.
        f.debug_struct("RequestSigner")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

impl RequestSigner {
    /// Build from a key id and a PKCS#1 or PKCS#8 PEM private key body.
    pub fn from_pem(key_id: String, key_text: &str) -> Result<Self, crate::KalshiError> {
        Ok(Self {
            key_id,
            key: load_key(key_text)?,
        })
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Sign a Kalshi REST or WebSocket handshake request per the official spec:
    /// RSA-PSS(SHA-256) over `"{timestamp_ms}{METHOD}{path_without_query}"`.
    pub fn sign_request(
        &self,
        timestamp_ms: u64,
        method: &str,
        path: &str,
    ) -> Result<String, crate::KalshiError> {
        let clean_path = strip_query(path);
        let payload = format!(
            "{timestamp_ms}{}{clean_path}",
            method.trim().to_ascii_uppercase()
        );
        let signing_key = BlindedSigningKey::<Sha256>::new(self.key.clone());
        let mut rng = thread_rng();
        let sig = signing_key.sign_with_rng(&mut rng, payload.as_bytes());
        Ok(base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()))
    }

    /// Backward-compatible helper signing a balance GET at `timestamp_ms`.
    pub fn timestamp_token(&self, timestamp_ms: u64) -> Result<String, crate::KalshiError> {
        self.sign_request(timestamp_ms, "GET", "/trade-api/v2/portfolio/balance")
    }
}

fn strip_query(path: &str) -> &str {
    path.split('?').next().unwrap_or(path)
}

fn load_key(key_text: &str) -> Result<RsaPrivateKey, crate::KalshiError> {
    RsaPrivateKey::from_pkcs1_pem(key_text)
        .or_else(|_| RsaPrivateKey::from_pkcs8_pem(key_text))
        .map_err(|_| crate::KalshiError::AuthConfig(String::from("RSA 私钥解析失败")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::pkcs8::EncodePrivateKey;
    use rsa::pss::VerifyingKey;
    use rsa::signature::Verifier as _;

    #[test]
    fn rsa_pss_signs_timestamp_method_and_clean_path() {
        let mut rng = thread_rng();
        let priv_key = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pkcs1 = priv_key.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap();
        let pkcs8 = priv_key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap();

        let s1 = RequestSigner::from_pem("k1".into(), &pkcs1).unwrap();
        let s8 = RequestSigner::from_pem("k8".into(), &pkcs8).unwrap();

        let sig_b64 = s1
            .sign_request(
                1_700_000_000_000,
                "get",
                "/trade-api/v2/portfolio/orders?ticker=KXBTC",
            )
            .unwrap();
        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(sig_b64)
            .unwrap();
        let verifying = VerifyingKey::<Sha256>::new(priv_key.to_public_key());
        let sig = rsa::pss::Signature::try_from(sig_bytes.as_slice()).unwrap();
        verifying
            .verify(b"1700000000000GET/trade-api/v2/portfolio/orders", &sig)
            .expect("RSA-PSS signature must verify against timestamp+METHOD+clean_path");

        assert!(s8.timestamp_token(1_700_000_000_000).is_ok());
    }
}
