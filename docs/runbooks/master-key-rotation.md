# Runbook: rotate the master key

**Criticality:** high. `AEGIS_MASTER_KEY` decrypts every stored provider credential. If it
has leaked (FA-005: it was printed into GitLab CI job logs, audit A-003), rotate it now.
Otherwise rotate it when someone who has seen it leaves, or on a schedule.

Introduced with audit A-039. Before that, the master key could not be replaced without
deleting and re-entering every stored credential.

---

## How rotation works

The gateway holds two kinds of master key:

| Variable | Used to | When it is set |
|---|---|---|
| `AEGIS_MASTER_KEY` | encrypt **and** decrypt | always |
| `AEGIS_MASTER_KEY_PREVIOUS` | decrypt only (comma-separated base64) | only during a rotation |

Every read tries the current key first and then each previous key. AES-GCM authenticates,
so a wrong key fails cleanly and is never mistaken for the right one. New data is only ever
written under the current key. So the order is: move the old key to "previous", put the new
key in "current", re-encrypt everything stored, then drop the old key.

`aegis-gateway rotate-master-key` does the re-encryption. It reads the same environment as
the gateway itself, and it:

- is a **dry run unless you pass `--apply`** (its transactions are `READ ONLY`);
- walks **every** encrypted column (table below) in batches, one transaction per batch, so
  an interrupted run can just be started again;
- skips rows the current key already opens, so a second run changes nothing;
- **deletes** durable-cache rows instead of re-encrypting them. They are regenerable, and
  cached customer prompts and answers sealed under a retired, possibly leaked key are not
  worth carrying forward. Expect a short dip in durable-cache hits afterwards;
- **seals** an organisation SMTP password or Resend API key that is still stored in
  plaintext (written by a gateway from before audit A-056), under the current key, whether
  or not a rotation is under way. The report counts these under `sealed` / `to seal`;
- lists, by table and row id, any row that no provided key opens, leaves it untouched, and
  exits non-zero;
- never prints a plaintext, a key or a ciphertext. It prints counts, column names and row ids.

| Column | Sealed with |
|---|---|
| `provider_credentials.encrypted_key` (BYOK provider keys) | the master key |
| `api_keys.encrypted_key` (API-key copies, see A-008) | the master key (legacy, `encrypted_key_version` 1) or the org's HKDF key (2) |
| `sso_connections.client_secret_encrypted` | the master key |
| `users.totp_secret_encrypted` | the user's HKDF key |
| `cache_entries.encrypted_response` (durable cache) | the org's HKDF key (deleted, not re-encrypted) |
| `captured_content.prompt_encrypted` / `response_encrypted` | the org's HKDF key |
| `organizations.settings -> 'email' -> 'smtp_password'` (org SMTP password, see A-056) | the org's HKDF key, as `{"v": 1, "ciphertext": "<base64>"}` inside the JSON document; or plaintext if written before A-056 (sealed by the tool, or by the gateway the first time it reads it) |
| `organizations.settings -> 'email' -> 'resend_api_key'` (org Resend API key, see A-056) | likewise |

HKDF keys are derived from the master key, so they rotate with it. Nothing else is stored
under the master key.

### After upgrading to the build that fixes A-056

Before A-056, organisation SMTP passwords and Resend API keys were stored in plaintext.
The upgraded gateway seals each one the first time it reads it (when that organisation's
settings page is opened or one of its alert emails is sent). To seal every remaining one
at once, without changing any key, run the tool once with `AEGIS_MASTER_KEY` alone:

```bash
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key          # expect "to seal" counts
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key --apply
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key          # expect nothing left
```

A database dump taken before this run holds those credentials in plaintext. Treat them as
exposed to whoever had that dump: rotate them at the mail provider (step 9).

Exit status: `0` means every row is readable (and, with `--apply`, now under the current
key). `1` means a row was unreadable, a row changed during the run, or the run failed. `2`
means a usage error.

---

## Before you start

1. **Take a database backup** (`docs/runbooks/restore.md`) and confirm it restores. It
   contains ciphertext under the **old** key, so keep the old key for as long as you keep
   that backup.
2. Keep the old key's value in the password manager until the end of step 8.
3. Pick a quiet window. The gateway stays up throughout. The rewrite holds row locks for
   milliseconds per batch.

---

## Steps

### 1. Generate the new key

```bash
openssl rand -base64 32
```

Store it in the password manager straight away. Never paste it into chat, a ticket, a
commit or a command that echoes it.

### 2. Configure both keys

**GitLab-deployed production:** Settings → CI/CD → Variables.

- `PROD_AEGIS_MASTER_KEY` = the **new** key.
- `PROD_AEGIS_MASTER_KEY_PREVIOUS` = the **old** key. Create it if it does not exist yet.
  The deploy job writes it into `infra/self-hosted.env` as `AEGIS_MASTER_KEY_PREVIOUS`.

Mark both *Protected* and *Masked*. If GitLab refuses to mask a value, set it anyway: the
deploy job never prints the env file, and it checks required settings by name only (A-003).

**Any other self-hosted install:** edit `infra/self-hosted.env`:

```bash
AEGIS_MASTER_KEY=<new key>
AEGIS_MASTER_KEY_PREVIOUS=<old key>
```

The gateway refuses to start if the previous key equals the current one. That would mean
the new key never went in, and a "rotation" would leave the old key in charge. It also
refuses an entry that is not valid 32-byte base64. Both errors name the entry by position,
never by value.

### 3. Deploy

Run the pipeline on `main` (or `docker compose ... up -d` for a manual install). Confirm
the gateway is healthy. Nothing is re-encrypted yet. Every read still works because the old
key is now a previous key.

### 4. Dry run

On the server:

```bash
docker ps --format '{{.Names}}' | grep gateway        # e.g. aegis-self-hosted-gateway-1
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key
echo "exit status: $?"
```

Expect `unreadable 0` on every line and an `OK` line saying how many rows `--apply` would
change. If any row is unreadable, see [Unreadable rows](#unreadable-rows) before you go on.

### 5. Apply

```bash
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key --apply
echo "exit status: $?"
```

Run it again until it exits `0`. A row the live gateway rewrote mid-run is skipped and
picked up next time.

### 6. Verify

```bash
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key
```

It must report `OK: every stored row already decrypts under AEGIS_MASTER_KEY alone.` with
nothing to rotate. Then check the paths customers use:

- Dashboard → Providers → **Test** on a stored credential. This decrypts it and calls the
  provider.
- Send one real request through the gateway with an Aegis key, on a model served by a BYOK
  credential. Expect a normal answer.
- If two-factor or SSO is in use, sign in once with each.

### 7. Remove the previous key and redeploy

Delete `PROD_AEGIS_MASTER_KEY_PREVIOUS` in GitLab, or leave it empty, or clear
`AEGIS_MASTER_KEY_PREVIOUS` in the env file. Then redeploy.

### 8. Final check, with the current key alone

```bash
docker exec aegis-self-hosted-gateway-1 aegis-gateway rotate-master-key
```

Exit `0` and `OK: every stored row already decrypts under AEGIS_MASTER_KEY alone.` means
the rotation is complete. If any row is now unreadable, something wrote under the old key
after step 5 (for example an old replica that was still running). Put the old key back as
previous (step 2), redeploy, and repeat steps 5 to 8.

Destroy the old key only once no backup taken before the rotation is still kept.

### 9. If the old key leaked: rotate what it protected

Rotation protects the database **from now on**. It cannot un-leak anything. Anyone who has
the old key and any database copy taken before step 5 (a backup, a dump, a stolen disk)
can still decrypt that copy. Treat everything in the table above as exposed:

- **Upstream provider keys** (OpenAI, Anthropic and the rest): create new keys in each
  provider's console, update them in Providers, and revoke the old ones there. This is the
  one that costs money if skipped.
- **SSO client secrets**: issue a new one at the identity provider and re-save the SSO
  connection.
- **Two-factor secrets**: ask affected users to disable and re-enrol two-factor.
- **Aegis API keys with a stored copy** (legacy copies, or orgs that allowed key reveal):
  revoke and reissue them.
- **Organisation SMTP passwords and Resend API keys** (Settings → Email in each
  organisation that configured its own mail provider): the organisation's owner rotates
  the credential at the mail provider and re-enters it. The report's `scanned` count for
  the two `organizations.settings.email.*` columns says how many organisations have one;
  `SELECT id, name FROM organizations WHERE settings->'email'->'smtp_password' IS NOT NULL
  OR settings->'email'->'resend_api_key' IS NOT NULL;` names them (it reads no secret).
- **Durable-cache content**: cached prompts and answers in an old dump are readable with
  the old key. Factor that into any customer notification.

---

## Unreadable rows

A row is unreadable when neither the current key nor any previous key opens it. The tool
never modifies one. Common causes:

- **The wrong previous key.** Check you moved the key the gateway was actually using.
- **More than one old key.** Rows written across an earlier key change need every old key.
  Set `AEGIS_MASTER_KEY_PREVIOUS=<old1>,<old2>`.
- **Rows written in development mode.** A gateway started without `AEGIS_MASTER_KEY` in
  development (or with `AEGIS_ENV` unset, A-006) encrypts under the published development
  key. To rotate those rows, add that key as one more previous key for the run, then remove
  it again:

  ```bash
  printf '%s' 'aegis-development-key-do-not-use' | base64
  ```

  Rows under that key were never confidential. Rotate the credentials in them (step 9).
- **An organisation email secret in a form this build does not know.** The two
  `organizations.settings.email.*` columns are unreadable when the stored JSON value is
  neither a string (pre-A-056 plaintext) nor `{"v": 1, "ciphertext": ...}`, or when the
  ciphertext opens under no provided key. The gateway treats such a value as "not
  configured" (mail falls back to the deployment's own provider) and the organisation's
  owner re-enters the credential in Settings → Email, which replaces it.
- **A key that is truly lost.** Those rows cannot be recovered by anyone. Durable-cache rows
  can be deleted safely, and only those: see below. Any other row means the customer
  re-enters that credential.

### Deleting unreadable durable-cache rows

Only when the key is truly lost (the dry run still lists `cache_entries.encrypted_response`
rows after every old key, including the development key, has been tried). Nothing else is
ever deleted this way: every other unreadable row is a customer credential that no
statement brings back.

The tool prints the exact statement after its row list, scoped to the ids it could not
read and nothing else, for example:

```
Durable-cache rows are regenerable. If their key is truly lost, this deletes exactly the
unreadable ones listed above and nothing else (docs/runbooks/master-key-rotation.md):
  DELETE FROM cache_entries WHERE id IN ('6f1c…', '9b02…');
```

Copy it as printed (it is `DELETE FROM cache_entries WHERE id IN (<those ids>);` and
never a bare `DELETE FROM cache_entries`), then run it against the database:

```bash
docker exec -i aegis-self-hosted-postgres-1 psql -U aegis -d aegis -v ON_ERROR_STOP=1 \
  -c "DELETE FROM cache_entries WHERE id IN ('<id>', '<id>');"
```

`psql` answers `DELETE <n>` with `n` equal to the number of ids listed. Then run the dry
run again: it must report `unreadable 0` for that column. Entries refill as traffic
repeats; expect a short dip in durable-cache hits.

---

## Rollback

- **Before `--apply`:** restore the old configuration (old key as `AEGIS_MASTER_KEY`, no
  previous key) and redeploy. Nothing was rewritten.
- **After `--apply`, or part-way through:** rotation is symmetric. Set
  `AEGIS_MASTER_KEY=<old>` and `AEGIS_MASTER_KEY_PREVIOUS=<new>`, redeploy, and run
  `rotate-master-key --apply` until it exits `0`. Durable-cache rows that were deleted do
  not come back. They refill as traffic repeats.
- **Never remove a key** while a dry run still reports rows that need it.
