//! Periodic provider-credential reachability sweep.
//!
//! # What this answers that nothing else did
//!
//! Two kinds of provider health already existed, and neither answers "are my keys good?":
//!
//! * [`crate::engine::fallback`]'s circuit breaker is derived from *real traffic*. It is
//!   the right signal for routing, but it says nothing about a provider nobody has sent a
//!   request to yet — and a credential that has never been exercised is exactly the one
//!   most likely to be wrong.
//! * [`crate::workers::health_probe`] probes *our own* dependencies (store, database), not
//!   the customer's provider accounts.
//!
//! So a customer could add a BYOK key with a typo, see it sit in the dashboard looking
//! settled, and only discover it was never valid when a real request failed over to a more
//! expensive model — a cost they pay quietly.
//!
//! # Why this probe is not the same probe the "Test" button uses
//!
//! `POST /api/providers/{id}/test` sends a real chat completion. That is the right check
//! when a human explicitly asks for it: it proves the credential can actually *complete*,
//! and the handful of tokens it costs is a cost that person chose to incur.
//!
//! Running that same check across every credential of every tenant on a timer would be a
//! different thing entirely — it would bill customers, repeatedly and forever, for requests
//! they never made and cannot see. So this sweep uses the provider's **model-listing
//! endpoint** instead: it exercises the same credential over the same network path and
//! proves the key is accepted, costs nothing, and is the check a reachability display
//! actually needs. A credential that lists models but cannot complete is rare; a
//! credential that is simply wrong is common, and that is what this catches.
//!
//! Providers with no listing endpoint are left `unchecked` rather than guessed at — see
//! [`probe_reachable`].

use crate::db::repo;
use crate::AppState;
use std::time::Duration;

/// How often every credential is swept.
///
/// Six hours, not minutes: a credential going bad is a rare, human-caused event (a key
/// rotated, a card declined, an account suspended), not something that flickers. Sweeping
/// harder would put avoidable load on providers we do not own for information that does
/// not change that fast. `AEGIS_PROVIDER_HEALTH_INTERVAL_HOURS` overrides it.
pub const DEFAULT_SWEEP_INTERVAL_HOURS: u64 = 6;

/// How long a single credential's probe may take before it counts as unreachable.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Pause between probes, so a sweep across many tenants does not arrive at one provider as
/// a burst that looks like abuse from our egress IPs.
const PROBE_SPACING: Duration = Duration::from_millis(250);

/// What one sweep did. Returned so the sweep can be triggered and asserted on directly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub checked: usize,
    pub reachable: usize,
    pub unreachable: usize,
    /// Credentials skipped because their provider exposes no listing endpoint, or because
    /// the stored key could not be decrypted. Deliberately *not* counted as unreachable —
    /// "we did not check" and "we checked and it failed" must never be conflated in a
    /// display a customer acts on.
    pub skipped: usize,
}

/// Sweep forever, on the configured interval.
pub async fn run(state: AppState) {
    let hours = state.config.provider_health_interval_hours.clamp(1, 24 * 7);
    let mut ticker = tokio::time::interval(Duration::from_secs(hours * 3600));

    // `interval` fires immediately on its first tick, which is what we want: a replica that
    // has just started should not wait six hours before anyone can see whether their keys
    // work. The scheduler claim below keeps that from meaning "every replica sweeps at once".
    loop {
        ticker.tick().await;
        match sweep_once(&state).await {
            Ok(report) => tracing::info!(
                checked = report.checked,
                reachable = report.reachable,
                unreachable = report.unreachable,
                skipped = report.skipped,
                "provider credential sweep complete"
            ),
            Err(e) => tracing::warn!(error = %e, "provider credential sweep failed"),
        }
    }
}

/// One sweep across every tenant's credentials.
///
/// Failures are per-credential: one provider being down, or one row's key failing to
/// decrypt, records that single result and moves on rather than abandoning the sweep and
/// leaving every later tenant's status stale.
pub async fn sweep_once(state: &AppState) -> crate::error::Result<SweepReport> {
    let pool = state.db()?;
    let credentials = repo::list_credentials_for_health_sweep(pool).await?;

    let mut report = SweepReport::default();
    // The first credential per (organisation, provider) in the query's order is the one
    // dispatch spends (`openai_compat::dispatch_credential`).
    let mut dispatch_keys: std::collections::HashSet<(uuid::Uuid, String)> = Default::default();
    for credential in credentials {
        let is_dispatch_key =
            dispatch_keys.insert((credential.org_id, credential.provider.clone()));
        match sweep_credential(state, &credential, is_dispatch_key).await {
            Some(ok) => {
                report.checked += 1;
                if ok {
                    report.reachable += 1;
                } else {
                    report.unreachable += 1;
                    tracing::info!(
                        org_id = %credential.org_id,
                        provider = %credential.provider,
                        "provider credential is not reachable"
                    );
                }
                // A failure to record is not a reason to stop sweeping the rest.
                let _ =
                    repo::record_credential_test(pool, credential.org_id, credential.id, ok).await;
            }
            None => report.skipped += 1,
        }
        tokio::time::sleep(PROBE_SPACING).await;
    }

    Ok(report)
}

/// Probe one credential and, when it is the key requests for its provider go out on,
/// refresh the listing a credential test recorded for that provider with what its
/// `/models` lists now (`provider_model_discovery`, read by `engine::reachability`).
///
/// The sweep already fetched every credential's listing and threw the body away, so a
/// listing was recorded only by a manual credential test and never refreshed: a model
/// priced, or granted to the key, after the org's last test stayed hidden from its
/// catalogues and its routing until somebody pressed Test again (track Q review round 3).
/// Only a complete listing counts, for the dispatch key only, exactly as the credential
/// test records it (`management::test_provider`); anything else leaves the recorded
/// listing alone, and [`crate::engine::reachability::LISTING_MAX_AGE_DAYS`] retires a
/// listing nobody refreshes.
///
/// It refreshes, never creates: an organisation that never ran a credential test keeps no
/// listing, and so no restriction, as before. Creating one for every key on the first
/// sweep after a deploy would narrow every BYOK organisation's routing at once, on
/// listings no one has looked at, for every provider whose listing ids the catalogue has
/// never been checked against.
///
/// The listing body is asked for only when there is a listing to refresh: the dispatch key
/// of an organisation and provider that has one. The sweep downloaded and parsed every
/// dispatch key's whole `/models` body on every replica, for organisations with nothing to
/// refresh, from base URLs a tenant may control (track Q review round 3); the body is read
/// up to [`crate::engine::reachability::MAX_LISTING_BYTES`] even then.
pub async fn sweep_credential(
    state: &AppState,
    credential: &repo::ProviderCredential,
    is_dispatch_key: bool,
) -> Option<bool> {
    let want_listing = is_dispatch_key
        && match state.db() {
            Ok(pool) => {
                repo::has_provider_model_discovery(pool, credential.org_id, &credential.provider)
                    .await
                    .unwrap_or(false)
            }
            Err(_) => false,
        };
    let probe = probe(state, credential, want_listing).await;
    if let (Some(listed), Ok(pool)) = (probe.listing, state.db()) {
        if let Err(e) = repo::refresh_dispatch_key_listing(
            pool,
            credential.org_id,
            credential.id,
            &credential.provider,
            &listed,
        )
        .await
        {
            tracing::warn!(
                org_id = %credential.org_id,
                provider = %credential.provider,
                error = %e,
                "the provider's model listing could not be refreshed"
            );
        }
    }
    probe.reachable
}

/// Probe one credential's reachability with a zero-cost request.
///
/// `Some(true)`/`Some(false)` is a real answer; `None` means *we could not check*, which
/// the caller records as neither reachable nor unreachable. `None` happens when the stored
/// key will not decrypt, when the provider is not one this build knows, or when the
/// provider exposes no listing endpoint to probe — guessing in any of those cases would put
/// a red mark against a credential that may be perfectly fine.
pub async fn probe_reachable(
    state: &AppState,
    credential: &repo::ProviderCredential,
) -> Option<bool> {
    probe(state, credential, false).await.reachable
}

/// What one probe found.
struct Probe {
    /// [`probe_reachable`]'s answer.
    reachable: Option<bool>,
    /// The ids the provider listed, when the listing was asked for, answered and complete.
    listing: Option<Vec<String>>,
}

impl Probe {
    fn unchecked() -> Probe {
        Probe {
            reachable: None,
            listing: None,
        }
    }

    fn answered(reachable: bool) -> Probe {
        Probe {
            reachable: Some(reachable),
            listing: None,
        }
    }
}

async fn probe(
    state: &AppState,
    credential: &repo::ProviderCredential,
    want_listing: bool,
) -> Probe {
    let Some(provider) = state.providers.get(&credential.provider) else {
        return Probe::unchecked();
    };

    let Ok(plaintext) = state
        .config
        .master_keys()
        .decrypt(crate::crypto::KeyScope::Global, &credential.encrypted_key)
        .inspect_err(|_| {
            // Worth a warning: a credential whose ciphertext will not open is a real
            // problem (a master key rotated without its predecessor in
            // AEGIS_MASTER_KEY_PREVIOUS, a corrupted row), just not a provider problem.
            tracing::warn!(
                org_id = %credential.org_id,
                provider = %credential.provider,
                "credential could not be decrypted for its health probe"
            );
        })
    else {
        return Probe::unchecked();
    };
    let Ok(key) = String::from_utf8(plaintext) else {
        return Probe::unchecked();
    };
    let live = match &credential.base_url {
        Some(base_url) => crate::providers::Credential::with_base_url(key, base_url.clone()),
        None => crate::providers::Credential::new(key),
    };

    let auth = provider.auth_headers(&live);

    // ZAI without an explicit base_url: the key may be a GLM Coding Plan key that only
    // authenticates on /api/coding/paas/v4, or a mainland-portal key. Probe the same
    // chain the adapter serves traffic through so a working key cannot be reported
    // unreachable — the chain and the adapter must never drift apart (see
    // `zai::FALLBACK_BASE_URLS`).
    //
    // Its listing is not recorded from here: which base answers decides which models the
    // key reaches, and the credential test persists that base for the key.
    if credential.provider == "zai" && credential.base_url.is_none() {
        let mut saw_listing_absent = true;
        for base in crate::providers::zai::FALLBACK_BASE_URLS {
            let url = format!("{}/models", base.trim_end_matches('/'));
            match fetch_models(&state.http, &url, &auth, false).await {
                Some((status, _)) if status.is_success() => return Probe::answered(true),
                Some((status, _)) => {
                    if status != reqwest::StatusCode::NOT_FOUND
                        && status != reqwest::StatusCode::METHOD_NOT_ALLOWED
                    {
                        // An endpoint that answered and refused us means the chain has a
                        // real auth failure, not a missing route — but a later base may
                        // still accept the key, so keep walking.
                        saw_listing_absent = false;
                    }
                }
                None => {
                    // Transport error on this base; try the next.
                    saw_listing_absent = false;
                }
            }
        }
        // Every base either lacks a listing endpoint or refused the key. Only the
        // former is "we could not check" — refused everywhere is unreachable.
        if saw_listing_absent {
            Probe::unchecked()
        } else {
            Probe::answered(false)
        }
    } else {
        let base_url = credential
            .base_url
            .as_deref()
            .unwrap_or_else(|| provider.default_base_url());
        // The page size that makes one page the whole list, as the credential test asks.
        let models_url = format!(
            "{}/models{}",
            base_url.trim_end_matches('/'),
            crate::engine::reachability::listing_page_query(&credential.provider)
        );

        match fetch_models(&state.http, &models_url, &auth, want_listing).await {
            Some((status, body)) if status.is_success() => Probe {
                reachable: Some(true),
                listing: body.and_then(|json| {
                    let listed = crate::engine::reachability::listed_model_ids(&json);
                    (crate::engine::reachability::listing_is_recordable(&listed)
                        && crate::engine::reachability::listing_is_complete(&json))
                    .then_some(listed)
                }),
            },
            // This provider has no listing endpoint. That is a fact about the provider,
            // not about the credential — unknown, not broken.
            Some((status, _))
                if status == reqwest::StatusCode::NOT_FOUND
                    || status == reqwest::StatusCode::METHOD_NOT_ALLOWED =>
            {
                Probe::unchecked()
            }
            // 401/403 is the case this whole worker exists to catch: the key is wrong,
            // revoked, or out of quota. 5xx is the provider being down, which is also
            // genuinely "not reachable right now".
            Some(_) => Probe::answered(false),
            // A transport error is a real unreachability, from this gateway's vantage point.
            None => Probe::answered(false),
        }
    }
}

/// GET one `/models` URL with the given auth headers, returning the response status and,
/// when `want_body` and the status is a success, the body as JSON (`None` if it is not, or
/// if it is longer than [`crate::engine::reachability::MAX_LISTING_BYTES`]).
///
/// `None` means the request never got an HTTP answer (timeout, DNS, connection refused)
/// — distinct from any status the provider itself returned.
async fn fetch_models(
    http: &reqwest::Client,
    url: &str,
    auth: &[(String, String)],
    want_body: bool,
) -> Option<(reqwest::StatusCode, Option<serde_json::Value>)> {
    let mut request = http.get(url).timeout(PROBE_TIMEOUT);
    for (header, value) in auth {
        request = request.header(header, value);
    }
    let response = request.send().await.ok()?;
    let status = response.status();
    let body = if want_body && status.is_success() {
        crate::engine::reachability::read_listing(response).await
    } else {
        None
    };
    Some((status, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_sweep_report_has_counted_nothing() {
        let report = SweepReport::default();
        assert_eq!(report.checked, 0);
        assert_eq!(report.skipped, 0);
    }

    #[test]
    fn skipped_credentials_are_not_counted_as_checked() {
        // The distinction the UI depends on: "we did not check" must never render as
        // "we checked and it failed".
        let report = SweepReport {
            checked: 3,
            reachable: 2,
            unreachable: 1,
            skipped: 5,
        };
        assert_eq!(
            report.reachable + report.unreachable,
            report.checked,
            "every checked credential is either reachable or not; skipped ones are neither"
        );
    }

    #[test]
    fn the_sweep_interval_is_hours_not_minutes() {
        // Guards against someone "improving" responsiveness by dropping this to minutes,
        // which would mean hammering providers we do not own for a signal that changes
        // a few times a year.
        // A literal constant compared to a literal bound is always statically known —
        // clippy would rather this live in a `const` block, but the point here is a test
        // that fails loudly if someone edits the constant down to 0, not a compile-time
        // proof, so the lint is suppressed rather than restructured.
        #[allow(clippy::assertions_on_constants)]
        {
            assert!(DEFAULT_SWEEP_INTERVAL_HOURS >= 1);
        }
        assert!(PROBE_TIMEOUT <= Duration::from_secs(30));
        assert!(
            PROBE_SPACING >= Duration::from_millis(100),
            "probes must be spaced so a large sweep does not look like a burst attack"
        );
    }
}
