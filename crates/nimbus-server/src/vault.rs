//! First-run setup and unlocking of the encryption vault.
//!
//! On first run we generate a data key (DEK), wrap it under both the
//! passphrase-derived key and a fresh recovery key, and persist the wrapped
//! forms. On later runs we re-derive the passphrase key and unwrap the DEK.
//! The DEK is held only in memory, inside the returned [`Vault`].

use base64::{engine::general_purpose::STANDARD, Engine};
use nimbus_crypto::{
    decode_recovery_key, derive_key, encode_recovery_key, generate_key, generate_salt, unwrap_key,
    wrap_key, Vault,
};
use sqlx::SqlitePool;

/// Result of unlocking the vault. `new_recovery_key` is `Some` only on first run.
pub struct VaultSetup {
    pub vault: Vault,
    pub new_recovery_key: Option<String>,
}

/// Unlock the existing vault, or initialize one on first run.
///
/// If `recovery_key` is provided it is used to unlock (recovery path); otherwise
/// the `passphrase` is used. On first run a new vault is created and its
/// one-time recovery key is returned.
pub async fn unlock_or_init(
    pool: &SqlitePool,
    passphrase: &str,
    recovery_key: Option<&str>,
) -> anyhow::Result<VaultSetup> {
    let existing: Option<(Vec<u8>, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT salt, wrapped_dek, wrapped_dek_recovery FROM vault WHERE id = 1")
            .fetch_optional(pool)
            .await?;

    if let Some((salt, wrapped_dek, wrapped_rec)) = existing {
        // Recovery path: unwrap the DEK with the supplied recovery key.
        if let Some(rk) = recovery_key {
            let recovery = decode_recovery_key(rk)
                .map_err(|_| anyhow::anyhow!("invalid recovery key format"))?;
            let dek = unwrap_key(&recovery, &wrapped_rec)
                .map_err(|_| anyhow::anyhow!("recovery key does not match this vault"))?;
            return Ok(VaultSetup {
                vault: Vault::new(dek),
                new_recovery_key: None,
            });
        }
        let kek = derive_key(passphrase, &salt)
            .map_err(|e| anyhow::anyhow!("key derivation failed: {e}"))?;
        let dek = unwrap_key(&kek, &wrapped_dek)
            .map_err(|_| anyhow::anyhow!("wrong encryption passphrase"))?;
        return Ok(VaultSetup {
            vault: Vault::new(dek),
            new_recovery_key: None,
        });
    }

    // First run: generate everything and persist the wrapped DEK.
    let salt = generate_salt();
    let dek = generate_key();
    let recovery = generate_key();
    let kek =
        derive_key(passphrase, &salt).map_err(|e| anyhow::anyhow!("key derivation failed: {e}"))?;
    let wrapped_dek = wrap_key(&kek, &dek).map_err(|e| anyhow::anyhow!("wrap failed: {e}"))?;
    let wrapped_rec = wrap_key(&recovery, &dek).map_err(|e| anyhow::anyhow!("wrap failed: {e}"))?;

    sqlx::query(
        "INSERT INTO vault (id, salt, wrapped_dek, wrapped_dek_recovery) VALUES (1, ?, ?, ?)",
    )
    .bind(salt.as_slice())
    .bind(wrapped_dek.as_slice())
    .bind(wrapped_rec.as_slice())
    .execute(pool)
    .await?;

    Ok(VaultSetup {
        vault: Vault::new(dek),
        new_recovery_key: Some(encode_recovery_key(&recovery)),
    })
}

/// Repo-safe backup of the vault material: only the *wrapped* DEK (two forms)
/// and the salt. Decrypting still requires the passphrase or recovery key, so
/// storing this in the (already ciphertext-only) repo preserves zero-knowledge
/// while making the drive survive loss of the local `/data` cache.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct VaultBackup {
    pub salt: String,
    pub wrapped_dek: String,
    pub wrapped_dek_recovery: String,
}

/// Whether a vault has been initialized in the local database.
pub async fn exists(pool: &SqlitePool) -> anyhow::Result<bool> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vault WHERE id = 1")
        .fetch_one(pool)
        .await?;
    Ok(n > 0)
}

/// Export the vault material (base64) for backing up to the repo.
pub async fn export_backup(pool: &SqlitePool) -> anyhow::Result<Option<VaultBackup>> {
    let row: Option<(Vec<u8>, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT salt, wrapped_dek, wrapped_dek_recovery FROM vault WHERE id = 1")
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(salt, dek, rec)| VaultBackup {
        salt: STANDARD.encode(salt),
        wrapped_dek: STANDARD.encode(dek),
        wrapped_dek_recovery: STANDARD.encode(rec),
    }))
}

/// Restore vault material from a repo backup into the local database. Only used
/// when no local vault row exists yet (fresh cache / lost `/data`), so it can
/// never overwrite a live vault.
pub async fn import_backup(pool: &SqlitePool, backup: &VaultBackup) -> anyhow::Result<()> {
    let salt = STANDARD.decode(&backup.salt)?;
    let dek = STANDARD.decode(&backup.wrapped_dek)?;
    let rec = STANDARD.decode(&backup.wrapped_dek_recovery)?;
    sqlx::query(
        "INSERT OR REPLACE INTO vault (id, salt, wrapped_dek, wrapped_dek_recovery) \
         VALUES (1, ?, ?, ?)",
    )
    .bind(salt)
    .bind(dek)
    .bind(rec)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn memory_pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn first_run_returns_recovery_key_then_unlocks_same_dek() {
        let pool = memory_pool().await;

        let first = unlock_or_init(&pool, "hunter2", None).await.unwrap();
        assert!(
            first.new_recovery_key.is_some(),
            "first run yields a recovery key"
        );
        let sealed = first.vault.seal(b"ctx", b"data").unwrap();

        // Re-unlock with the same passphrase: no new recovery key, same DEK.
        let again = unlock_or_init(&pool, "hunter2", None).await.unwrap();
        assert!(again.new_recovery_key.is_none());
        assert_eq!(again.vault.open(b"ctx", &sealed).unwrap(), b"data");
    }

    #[tokio::test]
    async fn wrong_passphrase_is_rejected() {
        let pool = memory_pool().await;
        unlock_or_init(&pool, "correct", None).await.unwrap();
        let result = unlock_or_init(&pool, "wrong", None).await;
        assert!(result.is_err());
        let msg = result.err().unwrap().to_string();
        assert!(msg.contains("wrong encryption passphrase"), "got: {msg}");
    }

    #[tokio::test]
    async fn recovery_key_unlocks_after_forgotten_passphrase() {
        let pool = memory_pool().await;
        let first = unlock_or_init(&pool, "original-pass", None).await.unwrap();
        let recovery = first.new_recovery_key.clone().unwrap();
        let sealed = first.vault.seal(b"ctx", b"important").unwrap();

        // Passphrase forgotten — unlock with the recovery key instead.
        let recovered = unlock_or_init(&pool, "totally-wrong", Some(&recovery))
            .await
            .unwrap();
        assert_eq!(recovered.vault.open(b"ctx", &sealed).unwrap(), b"important");
    }

    #[tokio::test]
    async fn bad_recovery_key_is_rejected() {
        let pool = memory_pool().await;
        let first = unlock_or_init(&pool, "pass", None).await.unwrap();
        let bogus = nimbus_crypto::encode_recovery_key(&nimbus_crypto::generate_key());
        // A well-formed but wrong recovery key must not unlock.
        let _ = first;
        let result = unlock_or_init(&pool, "pass", Some(&bogus)).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn vault_backup_survives_data_loss() {
        // The critical data-loss fix: export the wrapped-DEK material, simulate
        // losing /data (wipe the vault row), restore from the backup, and confirm
        // data sealed before the loss still decrypts — with the same passphrase.
        let pool = memory_pool().await;
        let first = unlock_or_init(&pool, "hunter2", None).await.unwrap();
        let sealed = first.vault.seal(b"docs/a.txt", b"important").unwrap();

        let backup = export_backup(&pool).await.unwrap().expect("vault exists");
        // Round-trip through JSON, exactly as it is stored in the repo.
        let json = serde_json::to_vec(&backup).unwrap();
        let restored: VaultBackup = serde_json::from_slice(&json).unwrap();

        // Simulate a lost /data cache.
        sqlx::query("DELETE FROM vault WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!exists(&pool).await.unwrap());

        // Restore and unlock again with the ORIGINAL passphrase.
        import_backup(&pool, &restored).await.unwrap();
        assert!(exists(&pool).await.unwrap());
        let again = unlock_or_init(&pool, "hunter2", None).await.unwrap();
        assert!(again.new_recovery_key.is_none(), "must not re-init");
        assert_eq!(
            again.vault.open(b"docs/a.txt", &sealed).unwrap(),
            b"important"
        );
    }
}
