//! Randomised Android device identity the current upstream expects.
//!
//! Since late 2025 the mobile BFF only serves signed requests that identify as
//! the **`com.community.oneroom`** Android package, with a UA / `x-client-info`
//! pair that must look like a real, unique handset: random Redmi model, OS
//! build, Google Advertising ID, network type and timezone. A fixed identity
//! is fingerprintable, so the core generates one per client instance —
//! exactly like the standalone MovieBox-TUI client does.
//!
//! The legacy fixed `com.community.mbox.in` v3/v4 blobs remain available via
//! [`crate::config::Config::identity_mode`] = `"legacy"`.

/// One generated handset identity: UA header + `x-client-info` JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// `user-agent` header value.
    pub user_agent: String,
    /// `x-client-info` header value (JSON, key order preserved at build time).
    pub client_info: String,
    /// `x-forwarded-for` value — a random looking Indian IP.
    pub spoofed_ip: String,
}

/// Random hex string of `len` characters.
pub(crate) fn random_hex(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| format!("{:x}", rng.gen_range(0..16u8)))
        .collect()
}

/// Random UUID-shaped string (hex blocks joined with `-`).
pub(crate) fn random_uuid() -> String {
    format!(
        "{}-{}-{}-{}-{}",
        random_hex(8),
        random_hex(4),
        random_hex(4),
        random_hex(4),
        random_hex(12)
    )
}

/// A random Indian-looking IPv4, sent as `x-forwarded-for`.
pub fn random_spoofed_ip() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    // Real consumer ISP prefixes seen in the wild for this service.
    let prefixes: &[&str] = &[
        "103.241", "49.36", "117.195", "106.198", "122.162", "157.32", "182.70", "103.58", "27.60",
        "59.90",
    ];
    let prefix = prefixes[rng.gen_range(0..prefixes.len())];
    let c: u8 = rng.gen_range(1..254);
    let d: u8 = rng.gen_range(1..254);
    format!("{prefix}.{c}.{d}")
}

/// Android build fingerprints paired with each OS version.
const ANDROID_VERSIONS: &[(&str, &str)] = &[
    ("9", "PQ3A.190605.03081104"),
    ("10", "QP1A.191005.007.A3"),
    ("11", "RP1A.200720.011"),
    ("12", "S1B.220414.015"),
    ("13", "TQ2A.230405.003"),
];

/// Redmi models the real app population reports (model, brand).
const REDMI_DEVICES: &[(&str, &str)] = &[
    ("23078RKD5C", "Redmi"),
    ("2201117TY", "Redmi"),
    ("2201117TG", "Redmi"),
    ("22101316G", "Redmi"),
    ("21121210G", "Redmi"),
    ("M2012K11AG", "Redmi"),
    ("M2007J20CG", "Redmi"),
];

/// App version codes in current circulation.
const VERSION_CODES: &[i64] = &[50020117, 50020118, 50020119, 50020120, 50020121];

/// Network types reported in `x-client-info.net`.
const NETWORK_TYPES: &[&str] = &["NETWORK_WIFI", "NETWORK_MOBILE"];

/// Timezones reported in `x-client-info.timezone`.
const TIMEZONES: &[&str] = &[
    "Asia/Kolkata",
    "Asia/Shanghai",
    "Asia/Tokyo",
    "America/New_York",
    "Europe/London",
];

/// App version name of the oneroom package.
pub const ONEROOM_VERSION_NAME: &str = "4.0.01.0813.03";
/// Cronet version in the oneroom user agent.
pub const ONEROOM_CRONET: &str = "Cronet/135.0.7012.3";

/// Generate a fresh random handset identity for this client run.
pub fn generate() -> Identity {
    use rand::Rng;
    let mut rng = rand::thread_rng();

    let android = ANDROID_VERSIONS[rng.gen_range(0..ANDROID_VERSIONS.len())];
    let device = REDMI_DEVICES[rng.gen_range(0..REDMI_DEVICES.len())];
    let version_code = VERSION_CODES[rng.gen_range(0..VERSION_CODES.len())];
    let network = NETWORK_TYPES[rng.gen_range(0..NETWORK_TYPES.len())];
    let timezone = TIMEZONES[rng.gen_range(0..TIMEZONES.len())];
    let gaid = random_uuid();
    let device_id = random_hex(32);

    let user_agent = format!(
        "com.community.oneroom/{} (Linux; U; Android {}; en_US; {}; Build/{}; {})",
        version_code, android.0, device.0, android.1, ONEROOM_CRONET
    );

    let client_info = format!(
        r#"{{"package_name":"com.community.oneroom","version_name":"{}","version_code":{},"os":"android","os_version":"{}","install_ch":"ps","device_id":"{}","install_store":"ps","gaid":"{}","brand":"{}","model":"{}","system_language":"en","net":"{}","region":"US","timezone":"{}","sp_code":"40401","X-Play-Mode":"2"}}"#,
        ONEROOM_VERSION_NAME,
        version_code,
        android.0,
        device_id,
        gaid,
        device.1,
        device.0,
        network,
        timezone
    );

    Identity {
        user_agent,
        client_info,
        spoofed_ip: random_spoofed_ip(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_identity_looks_like_the_oneroom_app() {
        let id = generate();
        assert!(id.user_agent.contains("com.community.oneroom/500201"));
        assert!(id.user_agent.contains("Cronet/135.0.7012.3"));
        assert!(id.user_agent.contains("en_US"));

        let parsed: serde_json::Value =
            serde_json::from_str(&id.client_info).expect("client_info is valid JSON");
        assert_eq!(parsed["package_name"], "com.community.oneroom");
        assert_eq!(parsed["version_name"], ONEROOM_VERSION_NAME);
        assert_eq!(parsed["sp_code"], "40401");
        assert_eq!(parsed["X-Play-Mode"], "2");
        let code = parsed["version_code"]
            .as_i64()
            .expect("version_code is a number");
        assert!((50020117..=50020121).contains(&code));
        assert!(parsed["device_id"].as_str().unwrap().len() == 32);
        assert!(
            parsed["gaid"]
                .as_str()
                .unwrap()
                .chars()
                .filter(|c| *c == '-')
                .count()
                == 4
        );
    }

    #[test]
    fn every_identity_in_a_sample_is_unique() {
        let a = generate();
        let b = generate();
        // device_id / gaid / build fingerprint make collisions near-impossible
        assert_ne!(a.client_info, b.client_info);
    }

    #[test]
    fn spoofed_ip_shape() {
        for _ in 0..20 {
            let ip = random_spoofed_ip();
            let parts: Vec<&str> = ip.split('.').collect();
            assert_eq!(parts.len(), 4, "dotted quad: {ip}");
            for p in parts {
                assert!(!p.is_empty());
                assert!(p.chars().all(|c| c.is_ascii_digit()));
            }
        }
    }
}
