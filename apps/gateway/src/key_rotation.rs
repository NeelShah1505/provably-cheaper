//! Master-key rotation: `aegis-gateway rotate-master-key` (audit A-039).
//!
//! Before this existed the master key could not be replaced. Every BYOK credential, SSO
//! client secret, TOTP secret, API-key copy, organisation SMTP/Resend secret and
//! durable-cache entry is sealed under the key in `AEGIS_MASTER_KEY` or a key derived from
//! it, so a leaked key — the CI log leak, A-003 — could only be retired by deleting and
//! re-entering every credential.
//!
//! The procedure (`docs/runbooks/master-key-rotation.md`): the new key becomes
//! `AEGIS_MASTER_KEY`, the old one moves to `AEGIS_MASTER_KEY_PREVIOUS`, the gateway keeps
//! reading everything through [`MasterKeys`], and this walk re-encrypts every stored row
//! under the new key so the old one can be dropped.
//!
//! # Guarantees
//!
//! * **Dry run by default.** Without `--apply` nothing is written: each batch runs in a
//!   `READ ONLY` transaction, so even a bug here could not write.
//! * **Every encrypted column**, from [`EncryptedColumn::ALL`].
//! * **Batches, one transaction each**, in primary-key order. An interrupted run keeps
//!   every batch it committed and the next run carries on from there.
//! * **Idempotent.** A row the current key already opens is skipped, so running twice
//!   changes nothing the second time.
//! * **Never guesses.** A row no provided key opens is listed by column and id and left
//!   exactly as it is, and the command exits non-zero.
//! * **Never prints a secret**: no plaintext, no key, no ciphertext — only counts, column
//!   names and row ids.
//! * **Durable-cache rows are deleted rather than re-encrypted** — regenerable data; see
//!   [`repo::delete_cache_entry_if_unchanged`] for the reasoning.
//! * **Plaintext organisation email secrets are sealed** (audit A-056): an SMTP password
//!   or Resend key a pre-A-056 gateway stored in plaintext is sealed under the current key,
//!   whether or not a rotation is under way, so one `--apply` run clears them all. The
//!   gateway also seals each one the first time it reads it.

use crate::config::Config;
use crate::crypto::{KeyGeneration, KeyScope, MasterKeys};
use crate::db::repo::{self, EncryptedColumn, EncryptedValue, KeyCopyScheme, StoredEmailSecret};
use crate::error::{AegisError, Result};
use sqlx::PgPool;
use std::fmt::Write as _;
use uuid::Uuid;

/// Rows per transaction unless `--batch-size` says otherwise. Small enough that a batch
/// holds its row locks for milliseconds while the live gateway keeps serving.
pub const DEFAULT_BATCH_SIZE: i64 = 200;

const MAX_BATCH_SIZE: i64 = 10_000;

/// `--help` text.
pub const USAGE: &str = "\
Usage: aegis-gateway rotate-master-key [--apply] [--batch-size N]

Re-encrypts every stored secret under AEGIS_MASTER_KEY, opening each one with
AEGIS_MASTER_KEY or any key in AEGIS_MASTER_KEY_PREVIOUS (comma-separated, base64).
Reads the same environment as the gateway itself (DATABASE_URL, AEGIS_ENV, ...).

  (no flags)        dry run: report what would change, write nothing
  --apply           re-encrypt; durable-cache rows are deleted instead (regenerable),
                    and organisation email secrets still in plaintext are sealed
  --batch-size N    rows per transaction, 1-10000 (default 200)

Exit status: 0 when every row is readable (and, with --apply, now under the current
key); 1 when a row could not be decrypted or changed while the run was in progress,
or on any error; 2 on a usage error. See docs/runbooks/master-key-rotation.md.";

/// How to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationOptions {
    /// Write. `false` is a dry run.
    pub apply: bool,
    pub batch_size: i64,
}

impl Default for RotationOptions {
    fn default() -> RotationOptions {
        RotationOptions {
            apply: false,
            batch_size: DEFAULT_BATCH_SIZE,
        }
    }
}

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run(RotationOptions),
    Help,
}

/// Parse the arguments after `rotate-master-key`.
///
/// An unrecognised argument is named by position, not echoed: the likeliest stray argument
/// to this particular command is a key pasted in the wrong place.
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> std::result::Result<Command, String> {
    let mut options = RotationOptions::default();
    let mut position = 0;
    let mut args = args.iter().map(AsRef::as_ref);
    while let Some(arg) = args.next() {
        position += 1;
        match arg {
            "--apply" => options.apply = true,
            "-h" | "--help" => return Ok(Command::Help),
            "--batch-size" => {
                position += 1;
                let raw = args
                    .next()
                    .ok_or_else(|| "--batch-size needs a number".to_string())?;
                options.batch_size = parse_batch_size(raw)?;
            }
            other => match other.strip_prefix("--batch-size=") {
                Some(raw) => options.batch_size = parse_batch_size(raw)?,
                None => return Err(format!("unrecognised argument at position {position}")),
            },
        }
    }
    Ok(Command::Run(options))
}

fn parse_batch_size(raw: &str) -> std::result::Result<i64, String> {
    match raw.trim().parse::<i64>() {
        Ok(size) if (1..=MAX_BATCH_SIZE).contains(&size) => Ok(size),
        _ => Err(format!(
            "--batch-size must be a whole number from 1 to {MAX_BATCH_SIZE}"
        )),
    }
}

/// What happened to one encrypted column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnReport {
    pub column: EncryptedColumn,
    /// Non-NULL values looked at.
    pub scanned: u64,
    /// Already under the current key: left alone.
    pub already_current: u64,
    /// Re-encrypted under the current key (in a dry run: would be).
    pub rotated: u64,
    /// Durable-cache rows deleted instead (in a dry run: would be).
    pub deleted: u64,
    /// Plaintext values sealed under the current key (in a dry run: would be). Only an
    /// organisation email secret stored before audit A-056 can be plaintext.
    pub sealed: u64,
    /// The live gateway rewrote the row between this run reading and writing it, so it
    /// was skipped; the next run sees the new value.
    pub changed_during_run: u64,
    /// Rows no provided key opens, by primary key. Never modified.
    pub unreadable: Vec<Uuid>,
}

impl ColumnReport {
    fn new(column: EncryptedColumn) -> ColumnReport {
        ColumnReport {
            column,
            scanned: 0,
            already_current: 0,
            rotated: 0,
            deleted: 0,
            sealed: 0,
            changed_during_run: 0,
            unreadable: Vec::new(),
        }
    }
}

/// Width of the column-name column in the report: the longest name, plus a space.
const NAME_WIDTH: usize = 44;

/// The result of one run, over every column.
#[derive(Debug, Clone)]
pub struct RotationReport {
    pub applied: bool,
    pub previous_keys: usize,
    pub columns: Vec<ColumnReport>,
}

impl RotationReport {
    /// One column's figures.
    pub fn column(&self, column: EncryptedColumn) -> Option<&ColumnReport> {
        self.columns.iter().find(|report| report.column == column)
    }

    pub fn unreadable_rows(&self) -> usize {
        self.columns.iter().map(|c| c.unreadable.len()).sum()
    }

    pub fn changed_during_run(&self) -> u64 {
        self.columns.iter().map(|c| c.changed_during_run).sum()
    }

    /// Exit status 0: every row was readable and, when applying, nothing was skipped.
    pub fn is_complete(&self) -> bool {
        self.unreadable_rows() == 0 && self.changed_during_run() == 0
    }

    /// The one statement an operator may run when the key behind some durable-cache rows
    /// is truly lost: those rows, by id, from `cache_entries` only. `None` when no cache
    /// row is unreadable.
    ///
    /// Printed rather than run. An unreadable row usually means a key is missing from
    /// `AEGIS_MASTER_KEY_PREVIOUS`, not lost, and a delete cannot be undone, so it stays the
    /// operator's explicit decision. Every other unreadable column is a customer
    /// credential that no statement brings back, so none is offered for those.
    pub fn unreadable_cache_delete_statement(&self) -> Option<String> {
        let ids = &self
            .column(EncryptedColumn::DurableCacheResponse)?
            .unreadable;
        if ids.is_empty() {
            return None;
        }
        let list = ids
            .iter()
            .map(|id| format!("'{id}'"))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!("DELETE FROM cache_entries WHERE id IN ({list});"))
    }

    /// The human-readable report: counts, column names and row ids — nothing secret.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if self.applied {
            let _ = writeln!(out, "aegis-gateway rotate-master-key --apply");
        } else {
            let _ = writeln!(
                out,
                "aegis-gateway rotate-master-key: DRY RUN, nothing was written. \
                 Re-run with --apply to re-encrypt."
            );
        }
        let _ = writeln!(
            out,
            "Master keys: AEGIS_MASTER_KEY plus {} previous (AEGIS_MASTER_KEY_PREVIOUS).\n",
            self.previous_keys
        );

        let (rotated, deleted, sealed) = if self.applied {
            ("rotated", "deleted", "sealed")
        } else {
            ("to rotate", "to delete", "to seal")
        };
        let _ = writeln!(
            out,
            "{:<NAME_WIDTH$} {:>8} {:>8} {:>10} {:>10} {:>8} {:>11}",
            "column", "rows", "current", rotated, deleted, sealed, "unreadable"
        );
        for c in &self.columns {
            let _ = writeln!(
                out,
                "{:<NAME_WIDTH$} {:>8} {:>8} {:>10} {:>10} {:>8} {:>11}",
                c.column.name(),
                c.scanned,
                c.already_current,
                c.rotated,
                c.deleted,
                c.sealed,
                c.unreadable.len()
            );
        }

        let unreadable = self.unreadable_rows();
        if unreadable > 0 {
            let _ = writeln!(
                out,
                "\nUnreadable: no provided key opens these rows. They were left exactly as \
                 they are."
            );
            for c in &self.columns {
                for id in &c.unreadable {
                    let _ = writeln!(out, "  {:<NAME_WIDTH$} {id}", c.column.name());
                }
            }
            if let Some(statement) = self.unreadable_cache_delete_statement() {
                let _ = writeln!(
                    out,
                    "\nDurable-cache rows are regenerable. If their key is truly lost, this \
                     deletes exactly the unreadable ones listed above and nothing else \
                     (docs/runbooks/master-key-rotation.md):\n  {statement}"
                );
            }
        }

        let changed = self.changed_during_run();
        if changed > 0 {
            let _ = writeln!(
                out,
                "\n{changed} row(s) changed while this ran and were skipped. Run again."
            );
        }

        let _ = writeln!(out);
        if unreadable > 0 {
            let _ = writeln!(
                out,
                "FAILED: {unreadable} row(s) are unreadable. Add the key that wrote them to \
                 AEGIS_MASTER_KEY_PREVIOUS and run again."
            );
        } else if changed > 0 {
            let _ = writeln!(out, "INCOMPLETE: run again until it reports no changes.");
        } else if self.applied {
            let _ = writeln!(
                out,
                "OK: every row read is now under the current AEGIS_MASTER_KEY. Run once more \
                 without --apply to confirm, then remove AEGIS_MASTER_KEY_PREVIOUS."
            );
        } else {
            let pending: u64 = self
                .columns
                .iter()
                .map(|c| c.rotated + c.deleted + c.sealed)
                .sum();
            if pending == 0 {
                let _ = writeln!(
                    out,
                    "OK: every stored row already decrypts under AEGIS_MASTER_KEY alone."
                );
            } else {
                let _ = writeln!(
                    out,
                    "OK: every row is readable. --apply would change {pending}."
                );
            }
        }
        out
    }
}

/// How one stored value stands against the configured keys.
enum Outcome {
    /// Opens under the current key.
    Current,
    /// Opens only under a previous key; carries the plaintext to re-seal.
    Previous(Vec<u8>),
    /// Not encrypted at all: an organisation email secret stored before audit A-056.
    /// Carries the secret to seal.
    Plaintext(Vec<u8>),
    /// No provided key opens it, or its scheme is unknown.
    Unreadable,
}

/// The key scope a stored value was sealed with. `None` for an `api_keys` copy whose
/// `encrypted_key_version` this build does not know.
fn scope_of<'s>(
    column: EncryptedColumn,
    value: &EncryptedValue,
    owner: &'s str,
) -> Option<KeyScope<'s>> {
    match column {
        EncryptedColumn::ProviderCredentialKey | EncryptedColumn::SsoClientSecret => {
            Some(KeyScope::Global)
        }
        // A rotation changes the key, never the scheme: a legacy copy stays legacy (and
        // stays unrevealable unless its organisation allows reveal), just under the new
        // global key.
        EncryptedColumn::ApiKeyCopy => match KeyCopyScheme::from_i16(value.scheme?)? {
            KeyCopyScheme::LegacyGlobal => Some(KeyScope::Global),
            KeyCopyScheme::Tenant => Some(KeyScope::Tenant(owner)),
        },
        EncryptedColumn::TotpSecret => Some(KeyScope::User(owner)),
        EncryptedColumn::DurableCacheResponse
        | EncryptedColumn::CapturedPrompt
        | EncryptedColumn::CapturedResponse
        | EncryptedColumn::OrgSmtpPassword
        | EncryptedColumn::OrgResendApiKey => Some(KeyScope::Tenant(owner)),
    }
}

fn classify(keys: MasterKeys<'_>, scope: Option<KeyScope<'_>>, ciphertext: &[u8]) -> Outcome {
    let Some(scope) = scope else {
        return Outcome::Unreadable;
    };
    match keys.decrypt_with_generation(scope, ciphertext) {
        Ok((_, KeyGeneration::Current)) => Outcome::Current,
        Ok((plaintext, KeyGeneration::Previous)) => Outcome::Previous(plaintext),
        Err(_) => Outcome::Unreadable,
    }
}

/// [`classify`] one stored value of `column`. An organisation email secret is a JSON value
/// ([`StoredEmailSecret`]) rather than raw ciphertext: plaintext is reported as such, a
/// sealed value is classified by its blob, and any other form is unreadable.
fn outcome_of(
    keys: MasterKeys<'_>,
    column: EncryptedColumn,
    value: &EncryptedValue,
    owner: &str,
) -> Outcome {
    let scope = scope_of(column, value, owner);
    if !column.holds_email_secret() {
        return classify(keys, scope, &value.ciphertext);
    }
    let Some(secret) = StoredEmailSecret::from_json(&value.ciphertext) else {
        return Outcome::Unreadable;
    };
    if let Some(plaintext) = secret.plaintext() {
        return Outcome::Plaintext(plaintext.as_bytes().to_vec());
    }
    match secret.sealed_blob() {
        Some(blob) => classify(keys, scope, &blob),
        None => Outcome::Unreadable,
    }
}

/// `plaintext` sealed under the current key, in the stored form of `column`.
fn reseal(
    keys: MasterKeys<'_>,
    column: EncryptedColumn,
    scope: KeyScope<'_>,
    owner: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    if column.holds_email_secret() {
        StoredEmailSecret::seal(keys, owner, plaintext)?.to_json()
    } else {
        keys.encrypt(scope, plaintext)
    }
}

/// Walk every encrypted column and re-encrypt what only a previous key opens.
pub async fn rotate(
    pool: &PgPool,
    keys: MasterKeys<'_>,
    options: &RotationOptions,
) -> Result<RotationReport> {
    let mut columns = Vec::with_capacity(EncryptedColumn::ALL.len());
    for column in EncryptedColumn::ALL {
        columns.push(rotate_column(pool, keys, column, options).await?);
    }
    Ok(RotationReport {
        applied: options.apply,
        previous_keys: keys.previous_count(),
        columns,
    })
}

async fn rotate_column(
    pool: &PgPool,
    keys: MasterKeys<'_>,
    column: EncryptedColumn,
    options: &RotationOptions,
) -> Result<ColumnReport> {
    let mut report = ColumnReport::new(column);
    let mut after: Option<Uuid> = None;

    loop {
        let mut tx = pool.begin().await.map_err(AegisError::Database)?;
        if !options.apply {
            // "A dry run writes nothing", enforced by the database rather than by care.
            sqlx::query("SET TRANSACTION READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(AegisError::Database)?;
        }

        let batch =
            repo::encrypted_values_after(&mut tx, column, after, options.batch_size).await?;
        let Some(last) = batch.last() else {
            tx.rollback().await.map_err(AegisError::Database)?;
            break;
        };
        after = Some(last.id);

        for value in &batch {
            report.scanned += 1;
            let owner = value.owner_id.to_string();
            let scope = scope_of(column, value, &owner);
            let (plaintext, was_plaintext) = match outcome_of(keys, column, value, &owner) {
                Outcome::Current => {
                    report.already_current += 1;
                    continue;
                }
                Outcome::Unreadable => {
                    report.unreadable.push(value.id);
                    continue;
                }
                Outcome::Previous(plaintext) => (plaintext, false),
                Outcome::Plaintext(plaintext) => (plaintext, true),
            };
            let drop_instead = column == EncryptedColumn::DurableCacheResponse;

            if options.apply {
                let written = if drop_instead {
                    repo::delete_cache_entry_if_unchanged(&mut tx, value).await?
                } else {
                    let Some(scope) = scope else {
                        // `outcome_of` only answers `Previous` or `Plaintext` for a column
                        // with a known scope.
                        report.unreadable.push(value.id);
                        continue;
                    };
                    let fresh = reseal(keys, column, scope, &owner, &plaintext)?;
                    repo::replace_encrypted_value(&mut tx, column, value, &fresh).await?
                };
                if !written {
                    report.changed_during_run += 1;
                    continue;
                }
            }
            if drop_instead {
                report.deleted += 1;
            } else if was_plaintext {
                report.sealed += 1;
            } else {
                report.rotated += 1;
            }
        }

        if options.apply {
            tx.commit().await.map_err(AegisError::Database)?;
        } else {
            tx.rollback().await.map_err(AegisError::Database)?;
        }
        if (batch.len() as i64) < options.batch_size {
            break;
        }
    }

    Ok(report)
}

/// `aegis-gateway rotate-master-key …`: parse, run against the environment's database,
/// print the report, and return the process exit status.
pub async fn run_cli<S: AsRef<str>>(args: &[S]) -> i32 {
    let options = match parse_args(args) {
        Ok(Command::Run(options)) => options,
        Ok(Command::Help) => {
            println!("{USAGE}");
            return 0;
        }
        Err(message) => {
            eprintln!("rotate-master-key: {message}\n\n{USAGE}");
            return 2;
        }
    };

    // The gateway's own configuration loader, so the keys are parsed and validated exactly
    // as the running gateway parses them. Its errors name variables, never values.
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("rotate-master-key: {error}");
            return 1;
        }
    };
    if config.database_url.is_none() {
        eprintln!("rotate-master-key: DATABASE_URL is not set");
        return 1;
    }
    let pool = match crate::db::pool::connect(&config).await {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!(
                "rotate-master-key: could not connect to the database: {}",
                detail(&error)
            );
            return 1;
        }
    };

    match rotate(&pool, config.master_keys(), &options).await {
        Ok(report) => {
            print!("{}", report.render());
            if report.is_complete() {
                0
            } else {
                1
            }
        }
        Err(error) => {
            eprintln!("rotate-master-key failed: {}", detail(&error));
            1
        }
    }
}

/// An operator-facing error. A database error's own text ("column … does not exist",
/// "connection refused") is what tells them to deploy first or fix `DATABASE_URL`; the
/// client-facing `Display` deliberately hides it, and none of it carries a secret.
fn detail(error: &AegisError) -> String {
    match error {
        AegisError::Database(inner) => format!("database error: {inner}"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto;

    #[test]
    fn a_bare_invocation_is_a_dry_run() {
        assert_eq!(
            parse_args::<&str>(&[]).unwrap(),
            Command::Run(RotationOptions::default())
        );
        assert!(!RotationOptions::default().apply);
    }

    #[test]
    fn apply_and_batch_size_parse_in_either_form() {
        let Command::Run(options) = parse_args(&["--apply", "--batch-size", "50"]).unwrap() else {
            panic!("expected a run");
        };
        assert!(options.apply);
        assert_eq!(options.batch_size, 50);

        let Command::Run(options) = parse_args(&["--batch-size=7"]).unwrap() else {
            panic!("expected a run");
        };
        assert!(!options.apply);
        assert_eq!(options.batch_size, 7);

        assert_eq!(parse_args(&["--help"]).unwrap(), Command::Help);
    }

    #[test]
    fn bad_arguments_are_refused_without_echoing_them() {
        let pasted_key = "c2VjcmV0LWtleS1tYXRlcmlhbC1nb2VzLWhlcmUtMzI=";
        let err = parse_args(&["--apply", pasted_key]).unwrap_err();
        assert!(err.contains("position 2"), "{err}");
        assert!(!err.contains(pasted_key), "{err}");

        for bad in [
            &["--batch-size"][..],
            &["--batch-size", "0"],
            &["--batch-size=abc"],
        ] {
            assert!(parse_args(bad).is_err(), "{bad:?}");
        }
        assert!(parse_args(&["--batch-size", "10001"]).is_err());
    }

    fn value(scheme: Option<i16>) -> EncryptedValue {
        EncryptedValue {
            id: Uuid::new_v4(),
            owner_id: Uuid::new_v4(),
            ciphertext: Vec::new(),
            scheme,
        }
    }

    #[test]
    fn every_column_maps_to_the_scope_its_writer_uses() {
        let owner = "11111111-1111-1111-1111-111111111111";
        let plain = value(None);
        assert_eq!(
            scope_of(EncryptedColumn::ProviderCredentialKey, &plain, owner),
            Some(KeyScope::Global)
        );
        assert_eq!(
            scope_of(EncryptedColumn::SsoClientSecret, &plain, owner),
            Some(KeyScope::Global)
        );
        assert_eq!(
            scope_of(EncryptedColumn::TotpSecret, &plain, owner),
            Some(KeyScope::User(owner))
        );
        for column in [
            EncryptedColumn::DurableCacheResponse,
            EncryptedColumn::CapturedPrompt,
            EncryptedColumn::CapturedResponse,
            EncryptedColumn::OrgSmtpPassword,
            EncryptedColumn::OrgResendApiKey,
        ] {
            assert_eq!(
                scope_of(column, &plain, owner),
                Some(KeyScope::Tenant(owner))
            );
        }
        assert_eq!(
            scope_of(EncryptedColumn::ApiKeyCopy, &value(Some(1)), owner),
            Some(KeyScope::Global)
        );
        assert_eq!(
            scope_of(EncryptedColumn::ApiKeyCopy, &value(Some(2)), owner),
            Some(KeyScope::Tenant(owner))
        );
        // An unknown scheme is reported, never guessed at.
        assert_eq!(
            scope_of(EncryptedColumn::ApiKeyCopy, &value(Some(9)), owner),
            None
        );
        assert_eq!(
            scope_of(EncryptedColumn::ApiKeyCopy, &value(None), owner),
            None
        );
    }

    #[test]
    fn rows_are_classified_by_the_key_that_opens_them() {
        let old = [2u8; 32];
        let new = [1u8; 32];
        let previous = [old];
        let keys = MasterKeys::new(&new, &previous);

        let under_new = crypto::encrypt(&new, b"x").unwrap();
        let under_old = crypto::encrypt(&old, b"x").unwrap();
        let under_other = crypto::encrypt(&[3u8; 32], b"x").unwrap();

        assert!(matches!(
            classify(keys, Some(KeyScope::Global), &under_new),
            Outcome::Current
        ));
        assert!(matches!(
            classify(keys, Some(KeyScope::Global), &under_old),
            Outcome::Previous(ref p) if p == b"x"
        ));
        assert!(matches!(
            classify(keys, Some(KeyScope::Global), &under_other),
            Outcome::Unreadable
        ));
        assert!(matches!(
            classify(keys, None, &under_new),
            Outcome::Unreadable
        ));
    }

    /// An organisation email secret exactly as the walk reads it: the value's JSON text.
    fn email_secret(owner: Uuid, json: &[u8]) -> EncryptedValue {
        EncryptedValue {
            id: owner,
            owner_id: owner,
            ciphertext: json.to_vec(),
            scheme: None,
        }
    }

    #[test]
    fn a056_email_secrets_are_classified_by_form_then_by_the_key_that_opens_them() {
        let old = [2u8; 32];
        let new = [1u8; 32];
        let previous = [old];
        let keys = MasterKeys::new(&new, &previous);
        let org = Uuid::new_v4();
        let owner = org.to_string();
        let sealed_under = |master: &[u8; 32]| {
            StoredEmailSecret::seal(MasterKeys::single(master), &owner, b"smtp-secret")
                .unwrap()
                .to_json()
                .unwrap()
        };

        for column in [
            EncryptedColumn::OrgSmtpPassword,
            EncryptedColumn::OrgResendApiKey,
        ] {
            let outcome = |json: &[u8]| outcome_of(keys, column, &email_secret(org, json), &owner);
            assert!(matches!(outcome(&sealed_under(&new)), Outcome::Current));
            assert!(matches!(
                outcome(&sealed_under(&old)),
                Outcome::Previous(ref p) if p == b"smtp-secret"
            ));
            // A pre-A-056 value: sealed whatever keys are configured.
            assert!(matches!(
                outcome(b"\"legacy-plaintext\""),
                Outcome::Plaintext(ref p) if p == b"legacy-plaintext"
            ));
            // Another key, another tenant, an unknown scheme, garbage: reported, untouched.
            assert!(matches!(
                outcome(&sealed_under(&[3u8; 32])),
                Outcome::Unreadable
            ));
            let elsewhere = StoredEmailSecret::seal(keys, &Uuid::new_v4().to_string(), b"x")
                .unwrap()
                .to_json()
                .unwrap();
            assert!(matches!(outcome(&elsewhere), Outcome::Unreadable));
            assert!(matches!(
                outcome(br#"{"v": 9, "ciphertext": "AAAA"}"#),
                Outcome::Unreadable
            ));
            assert!(matches!(outcome(b"not json"), Outcome::Unreadable));
            assert!(matches!(outcome(b"17"), Outcome::Unreadable));
        }

        // A bytea column holding the same bytes is never read as JSON.
        let plain_json = email_secret(org, b"\"legacy-plaintext\"");
        assert!(matches!(
            outcome_of(
                keys,
                EncryptedColumn::ProviderCredentialKey,
                &plain_json,
                &owner
            ),
            Outcome::Unreadable
        ));
    }

    #[test]
    fn a056_a_resealed_email_secret_is_sealed_json_under_the_current_key() {
        let new = [1u8; 32];
        let keys = MasterKeys::single(&new);
        let owner = Uuid::new_v4().to_string();
        let fresh = reseal(
            keys,
            EncryptedColumn::OrgResendApiKey,
            KeyScope::Tenant(&owner),
            &owner,
            b"re_resend_key",
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&fresh).contains("re_resend_key"));
        let secret = StoredEmailSecret::from_json(&fresh).expect("valid stored JSON");
        assert_eq!(secret.open(keys, &owner).as_deref(), Some("re_resend_key"));

        // Every other column gets raw ciphertext, as before.
        let raw = reseal(
            keys,
            EncryptedColumn::ProviderCredentialKey,
            KeyScope::Global,
            &owner,
            b"sk-provider",
        )
        .unwrap();
        assert_eq!(crypto::decrypt(&new, &raw).unwrap(), b"sk-provider");
    }

    fn sample_report(applied: bool, unreadable: Vec<Uuid>) -> RotationReport {
        RotationReport {
            applied,
            previous_keys: 1,
            columns: vec![
                ColumnReport {
                    rotated: 3,
                    scanned: 3,
                    ..ColumnReport::new(EncryptedColumn::ProviderCredentialKey)
                },
                ColumnReport {
                    deleted: 2,
                    scanned: 2 + unreadable.len() as u64,
                    unreadable,
                    ..ColumnReport::new(EncryptedColumn::DurableCacheResponse)
                },
            ],
        }
    }

    #[test]
    fn the_report_lists_unreadable_rows_by_column_and_id_and_fails() {
        let stray = Uuid::new_v4();
        let report = sample_report(true, vec![stray]);
        assert!(!report.is_complete());
        let text = report.render();
        assert!(text.contains("cache_entries.encrypted_response"), "{text}");
        assert!(text.contains(&stray.to_string()), "{text}");
        assert!(text.contains("FAILED"), "{text}");
    }

    #[test]
    fn a_clean_dry_run_says_what_apply_would_do() {
        let report = sample_report(false, Vec::new());
        assert!(report.is_complete());
        let text = report.render();
        assert!(text.contains("DRY RUN"), "{text}");
        assert!(text.contains("to rotate"), "{text}");
        assert!(text.contains("would change 5"), "{text}");
    }

    #[test]
    fn rows_skipped_mid_run_make_the_run_incomplete() {
        let mut report = sample_report(true, Vec::new());
        report.columns[0].changed_during_run = 1;
        assert!(!report.is_complete());
        assert!(report.render().contains("Run again"));
    }

    #[test]
    fn a056_sealed_plaintext_is_counted_and_a_dry_run_says_it_would_change() {
        let mut report = sample_report(false, Vec::new());
        report.columns.push(ColumnReport {
            scanned: 2,
            sealed: 2,
            ..ColumnReport::new(EncryptedColumn::OrgSmtpPassword)
        });
        let text = report.render();
        assert!(text.contains("to seal"), "{text}");
        assert!(
            text.contains("organizations.settings.email.smtp_password"),
            "{text}"
        );
        assert!(text.contains("would change 7"), "{text}");
        assert!(report.is_complete());
    }

    #[test]
    fn the_report_prints_a_delete_scoped_to_exactly_the_unreadable_cache_rows() {
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let mut report = sample_report(true, vec![first, second]);
        // An unreadable credential is listed, never offered for deletion.
        let credential = Uuid::new_v4();
        report.columns[0].unreadable.push(credential);

        let statement = report.unreadable_cache_delete_statement().unwrap();
        assert_eq!(
            statement,
            format!("DELETE FROM cache_entries WHERE id IN ('{first}', '{second}');")
        );
        assert!(!statement.contains(&credential.to_string()));
        assert!(report.render().contains(&statement));

        // Nothing to offer when no cache row is unreadable.
        let mut credentials_only = sample_report(true, Vec::new());
        credentials_only.columns[0].unreadable.push(credential);
        assert_eq!(credentials_only.unreadable_cache_delete_statement(), None);
        assert!(!credentials_only.render().contains("DELETE"));
    }
}
