//! Runtime-overridable endpoints, user agents and signing material.
//!
//! Everything the upstream service can change on its side lives here or in
//! [`crate::signing`]. When MovieBox migrates hosts / headers / app versions,
//! updating this struct (or loading a JSON override at runtime via
//! [`Config::from_json`]) is usually all the core needs — the app keeps using
//! the same functions and the same JSON shapes.
//!
//! ## 0.2.0 defaults
//!
//! - the mobile BFF is addressed through a **host pool** (`mobileHosts`)
//!   with automatic failover instead of a single `mobileBase`;
//! - the default identity is the randomised **`com.community.oneroom`**
//!   handset material ([`crate::identity`]), including the `x-client-build`
//!   build tag and `x-forwarded-for` spoofed IP headers;
//! - sessions bootstrap via `visitor-login` (see the protocol doc).
//!
//! Set `{"identityMode":"legacy"}` to restore the pre-0.2.0 fixed
//! `com.community.mbox.in` v3/v4 header set exactly.

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Default mobile BFF origin — the head of [`DEFAULT_MOBILE_HOSTS`].
pub const DEFAULT_MOBILE_BASE: &str = "https://api6.aoneroom.com";
/// Default mobile BFF host pool, tried head-first with failover.
pub const DEFAULT_MOBILE_HOSTS: &[&str] = &[
    "https://api6.aoneroom.com",
    "https://api5.aoneroom.com",
    "https://api4.aoneroom.com",
    "https://api4sg.aoneroom.com",
    "https://api3.aoneroom.com",
    "https://api6sg.aoneroom.com",
    "https://api.inmoviebox.com",
];
/// Default guest-token bootstrapper (ranking-list endpoint).
pub const DEFAULT_TOKEN_URL: &str = "https://apig.inmoviebox.com/wefeed-mobile-bff/tab/ranking-list?tabId=0&categoryType=4516404531735022304&page=1&perPage=1";
/// Visitor-login path used to obtain a session token (0.2.0+).
pub const VISITOR_LOGIN_PATH: &str = "/wefeed-mobile-bff/user-api/visitor-login";
/// Default web (h5) origin, used as global fallback.
pub const DEFAULT_H5_BASE: &str = "https://movie-box.co";
/// Default `Referer` sent on h5 calls.
pub const DEFAULT_H5_REFERER: &str = "https://mzfi.me/";

/// HMAC-MD5 key (base64) extracted from the original plugin's request signer.
pub const DEFAULT_SECRET_B64: &str = "76iRl07s0xSN9jqmEWAt79EBJZulIQIsV64FZr2O";

/// User-Agent of the v3 Android client (legacy identity).
pub const DEFAULT_UA_V3: &str = "com.community.mbox.in/50020042 (Linux; U; Android 16; en_IN; sdk_gphone64_x86_64; Build/BP22.250325.006; Cronet/133.0.6876.3)";
/// User-Agent of the v4 Android client (legacy identity).
pub const DEFAULT_UA_V4: &str = "com.community.mbox.in/50020126 (Linux; U; Android 14; en_IN; Pixel 8; Build/UD1A.230803.041; Cronet/145.0.7582.0)";
/// Desktop browser User-Agent for web (h5) calls.
pub const DEFAULT_UA_DESKTOP: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/154.0.0.0 Safari/537.36";
/// Mobile browser User-Agent for the play endpoint.
pub const DEFAULT_UA_MOBILE: &str = "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/154.0.0.0 Mobile Safari/537.36";

/// Value of [`Config::identity_mode`] enabling the oneroom identity (default).
pub const IDENTITY_MODE_ONEROOM: &str = "oneroom";
/// Value of [`Config::identity_mode`] restoring the pre-0.2.0 header set.
pub const IDENTITY_MODE_LEGACY: &str = "legacy";

/// Endpoints, headers material and knobs the upstream controls.
///
/// All fields serialize camelCase so a config blob is readable from Dart/JS
/// and from Rust. Unknown fields are ignored; missing fields fall back to the
/// compiled defaults ([`Config::default`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    /// Mobile BFF base, e.g. `https://api6.aoneroom.com`.
    ///
    /// Kept for compatibility with 0.1.x configs: when only `mobileBase` is
    /// overridden (and `mobileHosts` is left at its default pool), the
    /// override wins and requests stay on that single host.
    pub mobile_base: String,
    /// Mobile BFF host pool tried head-first with failover (0.2.0+).
    ///
    /// Overrides `mobileBase` when it differs from the compiled default pool.
    pub mobile_hosts: Vec<String>,
    /// Guest-token bootstrapper URL (any signed mobile GET that returns `x-user`).
    ///
    /// Used as the fallback when `visitor-login` fails.
    pub token_url: String,
    /// Web (h5) base, e.g. `https://movie-box.co`.
    pub h5_base: String,
    /// `Referer` header for h5 calls (the web player origin).
    pub h5_referer: String,
    /// Base64 HMAC-MD5 key used to sign mobile requests.
    pub secret_b64: String,
    /// User-Agent impersonating the v3 Android app (legacy identity only).
    pub ua_v3: String,
    /// User-Agent impersonating the v4 Android app (legacy identity only).
    pub ua_v4: String,
    /// Desktop browser User-Agent.
    pub ua_desktop: String,
    /// Mobile browser User-Agent.
    pub ua_mobile: String,
    /// Timezone sent in `x-client-info` (server uses it for release dates).
    pub timezone: String,
    /// Region sent in `x-client-info`.
    pub region: String,
    /// How long a cached mobile guest token stays fresh (ms) — legacy
    /// identity mode only; the oneroom session derives expiry from the JWT.
    pub guest_token_ttl_ms: u64,
    /// Client identity flavor: `"oneroom"` (default, randomised handset,
    /// build-tag + spoofed-IP headers) or `"legacy"` (pre-0.2.0 mbox.in).
    pub identity_mode: String,
    /// Replace the whole v3 `x-client-info` JSON (advanced; overrides built-in).
    pub client_info_v3: Option<String>,
    /// Replace the whole v4 `x-client-info` JSON (advanced; overrides built-in).
    pub client_info_v4: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mobile_base: DEFAULT_MOBILE_BASE.to_string(),
            mobile_hosts: DEFAULT_MOBILE_HOSTS.iter().map(|s| s.to_string()).collect(),
            token_url: DEFAULT_TOKEN_URL.to_string(),
            h5_base: DEFAULT_H5_BASE.to_string(),
            h5_referer: DEFAULT_H5_REFERER.to_string(),
            secret_b64: DEFAULT_SECRET_B64.to_string(),
            ua_v3: DEFAULT_UA_V3.to_string(),
            ua_v4: DEFAULT_UA_V4.to_string(),
            ua_desktop: DEFAULT_UA_DESKTOP.to_string(),
            ua_mobile: DEFAULT_UA_MOBILE.to_string(),
            timezone: "Asia/Calcutta".to_string(),
            region: "IN".to_string(),
            guest_token_ttl_ms: 3_600_000,
            identity_mode: IDENTITY_MODE_ONEROOM.to_string(),
            client_info_v3: None,
            client_info_v4: None,
        }
    }
}

impl Config {
    /// Serialize to a pretty JSON blob (camelCase keys).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("config serializes")
    }

    /// Parse a config JSON blob. Unknown fields are ignored; fields that are
    /// missing keep their defaults.
    pub fn from_json(json: &str) -> Result<Self> {
        Ok(serde_json::from_str(json)?)
    }

    /// Effective mobile host pool (failover order).
    ///
    /// 1. `mobileHosts`, when it differs from the compiled default pool
    ///    (an explicit override);
    /// 2. otherwise `mobileBase`, when it differs from the compiled default
    ///    (a 0.1.x-style single-host override);
    /// 3. otherwise the compiled default pool.
    pub fn hosts(&self) -> Vec<String> {
        let default_pool: Vec<String> =
            DEFAULT_MOBILE_HOSTS.iter().map(|s| s.to_string()).collect();
        if !self.mobile_hosts.is_empty() && self.mobile_hosts != default_pool {
            return self.mobile_hosts.clone();
        }
        if self.mobile_base != DEFAULT_MOBILE_BASE {
            return vec![self.mobile_base.clone()];
        }
        default_pool
    }

    /// Whether the randomised oneroom identity is active.
    pub fn is_oneroom(&self) -> bool {
        !self
            .identity_mode
            .eq_ignore_ascii_case(IDENTITY_MODE_LEGACY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_oneroom_defaults() {
        let c = Config::default();
        assert_eq!(c.mobile_base, "https://api6.aoneroom.com");
        assert_eq!(c.mobile_hosts.len(), 7);
        assert_eq!(c.mobile_hosts[0], "https://api6.aoneroom.com");
        assert!(c.token_url.starts_with("https://apig.inmoviebox.com/"));
        assert_eq!(c.h5_base, "https://movie-box.co");
        assert_eq!(c.guest_token_ttl_ms, 3_600_000);
        assert_eq!(c.identity_mode, "oneroom");
        assert!(c.client_info_v3.is_none() && c.client_info_v4.is_none());
        assert!(c.is_oneroom());
    }

    #[test]
    fn json_round_trip_and_partial_override() {
        let json = r#"{"mobileBase":"https://new-host.example","h5Base":"https://new-h5.example"}"#;
        let c = Config::from_json(json).unwrap();
        assert_eq!(c.mobile_base, "https://new-host.example");
        assert_eq!(c.h5_base, "https://new-h5.example");
        // untouched fields keep defaults
        assert_eq!(c.secret_b64, DEFAULT_SECRET_B64);
        assert_eq!(c.timezone, "Asia/Calcutta");

        let back = Config::from_json(&c.to_json()).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn hosts_resolution() {
        // default → full pool
        assert_eq!(Config::default().hosts().len(), 7);

        // 0.1.x single-host override (mobileHosts still the default pool)
        let legacy = Config::from_json(r#"{"mobileBase":"https://api3.aoneroom.com"}"#).unwrap();
        assert_eq!(legacy.hosts(), vec!["https://api3.aoneroom.com"]);

        // explicit host pool wins over everything
        let pool = Config::from_json(
            r#"{"mobileBase":"https://ignored.example","mobileHosts":["https://one.example","https://two.example"]}"#,
        )
        .unwrap();
        assert_eq!(
            pool.hosts(),
            vec!["https://one.example", "https://two.example"]
        );

        // an explicit pool equal to the compiled default is treated as "default"
        let same = Config::from_json(&Config::default().to_json()).unwrap();
        assert_eq!(same.hosts().len(), 7);
    }

    #[test]
    fn legacy_identity_mode_round_trips() {
        let c = Config::from_json(r#"{"identityMode":"legacy"}"#).unwrap();
        assert!(!c.is_oneroom());
        assert_eq!(c.identity_mode, "legacy");
    }
}
