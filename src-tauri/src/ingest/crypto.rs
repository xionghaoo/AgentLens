use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

const UNIT_SEPARATOR: &[u8] = b"\x1f";

pub fn hmac_fingerprint(secret_hex: &str, parts: &[&str]) -> String {
    let key = hex::decode(secret_hex).unwrap_or_else(|_| secret_hex.as_bytes().to_vec());
    let mut mac = HmacSha256::new_from_slice(&key).unwrap_or_else(|_| {
        HmacSha256::new_from_slice(&[0u8; 32]).expect("HMAC-SHA256 accepts 32-byte fallback key")
    });
    for part in parts {
        mac.update(part.as_bytes());
        mac.update(UNIT_SEPARATOR);
    }
    let digest = hex::encode(mac.finalize().into_bytes());
    digest.chars().take(32).collect()
}

pub fn sha256_buffer(buf: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(buf);
    hex::encode(hasher.finalize())
}

pub fn make_stable_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(UNIT_SEPARATOR);
    }
    let digest = hex::encode(hasher.finalize());
    format!("{}_{}", prefix, &digest[..20])
}

pub fn generate_secret_hex() -> String {
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    format!("{}{}", hex::encode(a.as_bytes()), hex::encode(b.as_bytes()))
}

pub fn load_or_create_hmac_secret(db: &rusqlite::Connection) -> anyhow::Result<String> {
    let existing: Option<String> = db
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            rusqlite::params!["hmac_secret_hex"],
            |row| row.get(0),
        )
        .optional_secret()?;
    if let Some(value) = existing {
        if !value.is_empty() {
            return Ok(value);
        }
    }
    let key = generate_secret_hex();
    let now = super::contract::now_utc();
    db.execute(
        "INSERT OR REPLACE INTO app_settings (key, value, updated_utc) VALUES (?1, ?2, ?3)",
        rusqlite::params!["hmac_secret_hex", key, now],
    )?;
    Ok(key)
}

trait OptionalSecret {
    fn optional_secret(self) -> anyhow::Result<Option<String>>;
}

impl OptionalSecret for Result<String, rusqlite::Error> {
    fn optional_secret(self) -> anyhow::Result<Option<String>> {
        match self {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
}
