//! Mobile-BFF visitor session: token, uid and expiry.
//!
//! A session token comes from `POST /wefeed-mobile-bff/user-api/visitor-login`
//! (or is absorbed from an `x-user` response header) and is a JWT whose
//! payload carries `uid`/`userId` and `exp`. Validity rules:
//!
//! - if an `exp` claim exists, the session is considered valid until 60 s
//!   before it;
//! - without an expiry claim the token is trusted for 7 days after creation;
//! - an empty token is never valid.

use base64::engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde_json::Value;

/// Fallback validity (seconds) when the token carries no `exp` claim.
const NO_EXPIRY_TTL_SECS: u64 = 7 * 24 * 3600;
/// Safety margin (seconds) subtracted from `exp`.
const EXPIRY_MARGIN_SECS: u64 = 60;

/// A mobile-BFF visitor session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    /// Bearer token.
    pub token: String,
    /// Visitor uid, from the login payload or the JWT claims.
    pub user_id: Option<String>,
    /// JWT `exp` (unix seconds) when present.
    pub expires_at: Option<u64>,
    /// Unix seconds of when this session was created/absorbed.
    pub created_at: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

impl Session {
    /// Build a session around a token, deriving uid/expiry from its JWT claims.
    ///
    /// `explicit_uid` (from the visitor-login response) wins over the claim.
    pub fn from_token(token: String, explicit_uid: Option<String>) -> Self {
        let (jwt_uid, jwt_exp) = parse_jwt_claims(&token);
        Self {
            user_id: explicit_uid.or(jwt_uid),
            expires_at: jwt_exp,
            token,
            created_at: now_secs(),
        }
    }

    /// Whether this session may still be used.
    pub fn is_valid(&self) -> bool {
        if self.token.trim().is_empty() {
            return false;
        }
        let now = now_secs();
        match self.expires_at {
            Some(exp) => now.saturating_add(EXPIRY_MARGIN_SECS) < exp,
            None => now < self.created_at.saturating_add(NO_EXPIRY_TTL_SECS),
        }
    }
}

/// Extract `(uid, exp)` from a JWT's payload, if present and decodable.
///
/// Accepts unpadded URL-safe, padded URL-safe and standard base64 payloads —
/// the upstream has been observed in all three encodings.
pub fn parse_jwt_claims(token: &str) -> (Option<String>, Option<u64>) {
    let Some(payload_b64) = token.split('.').nth(1) else {
        return (None, None);
    };
    let pad_len = (4 - (payload_b64.len() % 4)) % 4;
    let padded = format!("{payload_b64}{}", "=".repeat(pad_len));

    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| URL_SAFE.decode(&padded))
        .or_else(|_| B64_STANDARD.decode(&padded))
        .ok();
    let Some(bytes) = decoded else {
        return (None, None);
    };

    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return (None, None);
    };

    let uid = val
        .get("userId")
        .or_else(|| val.get("uid"))
        .or_else(|| val.get("sub"))
        .and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        });

    let exp = val.get("exp").and_then(|v| {
        if let Some(n) = v.as_u64() {
            Some(n)
        } else if let Some(n) = v.as_i64() {
            u64::try_from(n).ok()
        } else if let Some(s) = v.as_str() {
            s.parse::<u64>().ok()
        } else {
            None
        }
    });

    (uid, exp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_claims_parsing_valid() {
        let payload = r#"{"userId":"123456789","exp":1893456000,"role":"visitor"}"#;
        let b64 = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let token = format!("eyJhbGciOiJIUzI1NiJ9.{b64}.signature");

        let (uid, exp) = parse_jwt_claims(&token);
        assert_eq!(uid.as_deref(), Some("123456789"));
        assert_eq!(exp, Some(1893456000));
    }

    #[test]
    fn jwt_claims_padded_and_standard_b64() {
        let payload = r#"{"uid":42,"exp":2000000000}"#;
        // Standard base64 (with padding) in the middle segment.
        let b64 = B64_STANDARD.encode(payload.as_bytes());
        let token = format!("header.{b64}.sig");
        let (uid, exp) = parse_jwt_claims(&token);
        assert_eq!(uid.as_deref(), Some("42"));
        assert_eq!(exp, Some(2000000000));
    }

    #[test]
    fn jwt_garbage_is_tolerated() {
        assert_eq!(parse_jwt_claims("not-a-jwt"), (None, None));
        assert_eq!(parse_jwt_claims("a.b.c"), (None, None)); // b64 of garbage
        assert_eq!(parse_jwt_claims(""), (None, None));
    }

    #[test]
    fn session_validity_and_expiration() {
        let far_future = Session::from_token("t".to_string(), None);
        assert!(far_future.is_valid());

        // empty token never valid
        assert!(!Session::from_token("  ".to_string(), None).is_valid());

        // an expired claim kills it
        let mut expired = Session::from_token("t".to_string(), None);
        expired.expires_at = Some(100);
        assert!(!expired.is_valid());

        // a future exp keeps it alive
        let mut valid = Session::from_token("t".to_string(), None);
        valid.expires_at = Some(u64::MAX / 2);
        assert!(valid.is_valid());
    }

    #[test]
    fn explicit_uid_wins_over_claim() {
        let payload = r#"{"uid":"from-claim"}"#;
        let b64 = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let token = format!("h.{b64}.s");
        let s = Session::from_token(token, Some("explicit".to_string()));
        assert_eq!(s.user_id.as_deref(), Some("explicit"));
    }
}
