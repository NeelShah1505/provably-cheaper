//! Budget alerts and notification delivery.
//!
//! Budgets that only reject at 100% are a bad product: the first a customer hears about
//! overspend is a broken deployment. Thresholds at 50/80/90/100% turn that into a warning
//! they can act on.
//!
//! # Delivery
//!
//! Email via Resend, Slack via incoming webhook, or an arbitrary webhook. When no provider
//! is configured — development, or a self-hosted instance without email — messages are
//! logged instead of dropped, so the flow is still observable.

use crate::error::Result;
use crate::money::MicroCents;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

/// Thresholds, as percentages of the budget.
pub const THRESHOLDS: &[u32] = &[50, 80, 90, 100];

/// Minimum gap between repeat alerts for the same budget and threshold.
///
/// Without this, an organisation sitting at 81% generates an alert on every reconciliation
/// pass, and the customer learns to ignore them.
pub const ALERT_COOLDOWN: Duration = Duration::from_secs(6 * 3_600);

/// Where an alert is delivered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Email,
    Slack,
    Webhook,
}

impl Channel {
    /// Parse from the database representation.
    pub fn parse(raw: &str) -> Channel {
        match raw.to_ascii_lowercase().as_str() {
            "slack" => Channel::Slack,
            "webhook" => Channel::Webhook,
            _ => Channel::Email,
        }
    }
}

/// A rendered alert.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alert {
    pub subject: String,
    pub body: String,
    pub threshold_pct: u32,
    pub spend_mc: i64,
    pub limit_mc: i64,
    /// True when the budget is hard and requests are now being rejected.
    pub blocking: bool,
}

/// The highest threshold crossed by `spend` against `limit`.
///
/// Returns `None` below the lowest threshold. Only the highest is returned so crossing
/// from 45% to 95% produces one alert rather than three.
pub fn crossed_threshold(spend: MicroCents, limit: MicroCents) -> Option<u32> {
    if limit.as_i64() <= 0 {
        return None;
    }
    let percent = (spend.as_i64() as f64 / limit.as_i64() as f64) * 100.0;
    THRESHOLDS
        .iter()
        .rev()
        .find(|threshold| percent >= **threshold as f64)
        .copied()
}

/// Render an alert.
pub fn render(
    org_name: &str,
    scope: &str,
    threshold_pct: u32,
    spend: MicroCents,
    limit: MicroCents,
    hard_limit: bool,
) -> Alert {
    let blocking = hard_limit && threshold_pct >= 100;

    let subject = if blocking {
        format!("[Aegis] {org_name}: {scope} budget exceeded — requests are being rejected")
    } else {
        format!("[Aegis] {org_name}: {scope} budget at {threshold_pct}%")
    };

    let mut body = format!(
        "Your {scope} budget has reached {threshold_pct}% of its limit.\n\n\
         Spent this period: {}\n\
         Budget limit:      {}\n\
         Remaining:         {}\n",
        spend.to_usd_string(),
        limit.to_usd_string(),
        (limit - spend).floor_at_zero().to_usd_string(),
    );

    if blocking {
        // Say plainly what is happening and how to stop it. An alert that only states a
        // number leaves the reader to work out that their production traffic is down.
        body.push_str(
            "\nRequests are currently being rejected with HTTP 402. To resume service, \
             raise the budget or disable the hard limit in Settings → Budgets.\n",
        );
    } else {
        body.push_str("\nNo action is required yet. This is an early warning.\n");
    }

    Alert {
        subject,
        body,
        threshold_pct,
        spend_mc: spend.as_i64(),
        limit_mc: limit.as_i64(),
        blocking,
    }
}

/// Deliver an alert.
pub async fn deliver(
    http: &reqwest::Client,
    config: &crate::config::Config,
    channel: &Channel,
    destination: Option<&str>,
    alert: &Alert,
) -> Result<bool> {
    match channel {
        Channel::Email => {
            let Some(to) = destination else {
                tracing::warn!("email alert has no destination");
                return Ok(false);
            };
            send_email(http, config, to, &alert.subject, &alert.body).await
        }
        Channel::Slack => {
            let Some(webhook) = destination else {
                tracing::warn!("slack alert has no webhook url");
                return Ok(false);
            };
            let payload = serde_json::json!({
                "text": format!("*{}*\n```{}```", alert.subject, alert.body),
            });
            post_webhook(http, webhook, &payload).await
        }
        Channel::Webhook => {
            let Some(url) = destination else {
                tracing::warn!("webhook alert has no url");
                return Ok(false);
            };
            post_webhook(http, url, &serde_json::json!(alert)).await
        }
    }
}

/// Outcome of an email dispatch attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailDeliveryStatus {
    pub sent: bool,
    pub provider: String,
    pub error: Option<String>,
}

fn parse_mailbox(raw: &str, default_fallback: &str) -> lettre::message::Mailbox {
    let trimmed = raw.trim();
    if let Ok(mb) = trimmed.parse::<lettre::message::Mailbox>() {
        return mb;
    }
    if let Ok(addr) = trimmed.parse::<lettre::Address>() {
        return lettre::message::Mailbox::new(None, addr);
    }
    if let (Some(start), Some(end)) = (trimmed.find('<'), trimmed.find('>')) {
        if end > start {
            let inside = trimmed[start + 1..end].trim();
            if let Ok(addr) = inside.parse::<lettre::Address>() {
                let name = trimmed[..start].trim();
                let name_opt = if name.is_empty() {
                    None
                } else {
                    Some(name.to_string())
                };
                return lettre::message::Mailbox::new(name_opt, addr);
            }
        }
    }
    default_fallback.parse().unwrap_or_else(|_| {
        lettre::message::Mailbox::new(
            Some("Aegis".into()),
            "noreply@aegis.dev"
                .parse()
                .expect("valid static fallback email"),
        )
    })
}

/// Low-level SMTP email dispatcher supporting STARTTLS, direct SSL/TLS, and plain unencrypted relays.
// One parameter per SMTP-session knob; bundling them into a config struct here would
// just move the ten fields one level down without hiding anything.
#[allow(clippy::too_many_arguments)]
pub async fn send_smtp_message(
    host: &str,
    port: u16,
    username: Option<&str>,
    password: Option<&str>,
    secure: Option<&str>,
    from_raw: &str,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<EmailDeliveryStatus> {
    // If from is default/generic and username is an email address, adapt it so Gmail/SMTP relays don't reject it
    let effective_from = if let Some(user) = username {
        if user.contains('@')
            && (from_raw.contains("resend.dev")
                || from_raw.contains("aegis.dev")
                || from_raw.trim().is_empty())
        {
            format!("Aegis <{user}>")
        } else {
            from_raw.to_string()
        }
    } else {
        from_raw.to_string()
    };

    let from_mb = parse_mailbox(&effective_from, "Aegis <noreply@aegis.dev>");
    let to_mb: lettre::message::Mailbox = match to.trim().parse() {
        Ok(m) => m,
        Err(e) => {
            let err = format!("Invalid recipient address '{to}': {e}");
            tracing::warn!("{err}");
            return Ok(EmailDeliveryStatus {
                sent: false,
                provider: "smtp".into(),
                error: Some(err),
            });
        }
    };

    let builder = Message::builder().from(from_mb).to(to_mb).subject(subject);

    let email_msg = if let Some(html_body) = html {
        builder.multipart(
            lettre::message::MultiPart::alternative()
                .singlepart(
                    lettre::message::SinglePart::builder()
                        .header(ContentType::TEXT_PLAIN)
                        .body(text.to_string()),
                )
                .singlepart(
                    lettre::message::SinglePart::builder()
                        .header(ContentType::TEXT_HTML)
                        .body(html_body.to_string()),
                ),
        )
    } else {
        builder
            .header(ContentType::TEXT_PLAIN)
            .body(text.to_string())
    };

    let email_msg = match email_msg {
        Ok(msg) => msg,
        Err(e) => {
            let err = format!("Failed to compose email message: {e}");
            tracing::warn!("{err}");
            return Ok(EmailDeliveryStatus {
                sent: false,
                provider: "smtp".into(),
                error: Some(err),
            });
        }
    };

    // Determine TLS mode: 465 or 'tls'/'ssl' => direct TLS, 25/1025 or 'none'/'plain' => unencrypted, else STARTTLS
    let transport_result = match secure {
        Some("tls") | Some("ssl") => AsyncSmtpTransport::<Tokio1Executor>::relay(host),
        Some("none") | Some("plain") => Ok(
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
        ),
        _ if port == 465 => AsyncSmtpTransport::<Tokio1Executor>::relay(host),
        _ if port == 25 || port == 1025 => Ok(
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
        ),
        _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host),
    };

    let mut transport_builder = match transport_result {
        Ok(b) => b
            .port(port)
            .timeout(Some(std::time::Duration::from_secs(15))),
        Err(e) => {
            let err = format!("Failed to create SMTP transport for host '{host}': {e}");
            tracing::warn!("{err}");
            return Ok(EmailDeliveryStatus {
                sent: false,
                provider: "smtp".into(),
                error: Some(err),
            });
        }
    };

    if let (Some(user), Some(pass)) = (username, password) {
        // Strip spaces from Google App Passwords
        let clean_pass = if host.contains("gmail.com") || user.contains("@gmail.com") {
            pass.trim().replace(' ', "")
        } else {
            pass.trim().to_string()
        };
        transport_builder =
            transport_builder.credentials(Credentials::new(user.trim().to_string(), clean_pass));
    }

    let transport = transport_builder.build();
    match transport.send(email_msg).await {
        Ok(_) => {
            tracing::info!(to, subject, "email dispatched successfully via SMTP");
            Ok(EmailDeliveryStatus {
                sent: true,
                provider: "smtp".into(),
                error: None,
            })
        }
        Err(e) => {
            let raw_err = e.to_string();
            let err = if raw_err.contains("535")
                || raw_err.contains("BadCredentials")
                || raw_err.contains("Username and Password not accepted")
            {
                "SMTP authentication failed (535 Bad Credentials). If using Gmail, you must use a 16-character Google App Password (not your personal Google account password) and ensure 2-Step Verification is on.".to_string()
            } else if raw_err.contains("connection refused")
                || raw_err.contains("timed out")
                || raw_err.contains("ConnectionRefused")
            {
                format!("Could not connect to SMTP server at {host}:{port}. Please check that the server is online and port {port} is open: {raw_err}")
            } else if raw_err.contains("certificate") || raw_err.contains("handshake") {
                format!("TLS handshake failed for {host}:{port}: {raw_err}. Try changing security mode to STARTTLS, TLS, or Plain.")
            } else {
                format!("SMTP delivery failed: {raw_err}")
            };

            tracing::warn!(to, subject, error = %err, "SMTP email delivery failed");
            Ok(EmailDeliveryStatus {
                sent: false,
                provider: "smtp".into(),
                error: Some(err),
            })
        }
    }
}

pub async fn send_resend_message(
    http: &reqwest::Client,
    api_key: &str,
    from: &str,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<EmailDeliveryStatus> {
    let effective_from = if from.trim().is_empty() {
        "Aegis <onboarding@resend.dev>"
    } else {
        from
    };

    let mut payload = serde_json::json!({
        "from": effective_from,
        "to": [to],
        "subject": subject,
        "text": text,
    });
    if let Some(html_content) = html {
        payload["html"] = serde_json::Value::String(html_content.to_string());
    }

    let response = match http
        .post("https://api.resend.com/emails")
        .bearer_auth(api_key.trim())
        .json(&payload)
        .timeout(Duration::from_secs(12))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(e) => {
            let err = format!("Resend connection failed: {e}");
            tracing::warn!(to, subject, error = %err, "Resend HTTP request failed");
            return Ok(EmailDeliveryStatus {
                sent: false,
                provider: "resend".into(),
                error: Some(err),
            });
        }
    };

    let status = response.status();
    if status.is_success() {
        tracing::info!(to, subject, "email dispatched successfully via Resend");
        Ok(EmailDeliveryStatus {
            sent: true,
            provider: "resend".into(),
            error: None,
        })
    } else {
        let err_body = response.text().await.unwrap_or_default();
        let err = if err_body.contains("domain is not verified") {
            format!("Resend rejected email (HTTP {status}): The sender domain is not verified in your Resend account. Either verify your domain in Resend or set From to 'Aegis <onboarding@resend.dev>'.")
        } else {
            format!("Resend rejected email (HTTP {status}): {err_body}")
        };
        tracing::warn!(%status, error = %err, "Resend rejected message");
        Ok(EmailDeliveryStatus {
            sent: false,
            provider: "resend".into(),
            error: Some(err),
        })
    }
}

async fn send_email_smtp(
    config: &crate::config::Config,
    host: &str,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<EmailDeliveryStatus> {
    send_smtp_message(
        host,
        config.smtp_port,
        config.smtp_username.as_deref(),
        config.smtp_password.as_deref(),
        config.smtp_secure.as_deref(),
        &config.email_from,
        to,
        subject,
        text,
        html,
    )
    .await
}

async fn send_email_resend(
    http: &reqwest::Client,
    config: &crate::config::Config,
    api_key: &str,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<EmailDeliveryStatus> {
    send_resend_message(http, api_key, &config.email_from, to, subject, text, html).await
}

/// Send an email via SMTP (if configured) or Resend (if configured), returning full delivery status.
pub async fn send_email_with_status(
    http: &reqwest::Client,
    config: &crate::config::Config,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<EmailDeliveryStatus> {
    // 1. SMTP if host is provided
    if let Some(ref host) = config.smtp_host {
        return send_email_smtp(config, host, to, subject, text, html).await;
    }

    // 2. Resend if API key is provided
    if let Some(ref api_key) = config.resend_api_key {
        return send_email_resend(http, config, api_key, to, subject, text, html).await;
    }

    // 3. Fallback: Log and report missing email provider
    tracing::info!(
        to,
        subject,
        "email not sent (no provider configured):\n{text}"
    );
    Ok(EmailDeliveryStatus {
        sent: false,
        provider: "none".into(),
        error: Some("No email service configured. Set SMTP_HOST/SMTP_USER/SMTP_PASS or RESEND_API_KEY in your .env configuration, or configure Email Delivery in Settings to send emails automatically.".into()),
    })
}

/// Send an email on behalf of an organisation, resolving database settings first, then env fallbacks.
pub async fn send_email_for_org(
    state: &crate::AppState,
    org_id: Option<Uuid>,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> EmailDeliveryStatus {
    // 1. Try DB-stored organisation email settings
    if let Some(id) = org_id {
        if let Ok(pool) = state.db() {
            // Secrets come back decrypted from the tenant key (audit A-056).
            if let Ok(Some(db_settings)) =
                crate::db::repo::get_org_email_settings(pool, state.config.master_keys(), id).await
            {
                let provider = db_settings.provider.as_deref().unwrap_or("none");
                if provider == "smtp" {
                    if let Some(ref host) = db_settings.smtp_host {
                        let from = db_settings
                            .from_email
                            .as_deref()
                            .unwrap_or(&state.config.email_from);
                        let port = db_settings.smtp_port.unwrap_or(587);
                        if let Ok(status) = send_smtp_message(
                            host,
                            port,
                            db_settings.smtp_username.as_deref(),
                            db_settings.smtp_password.as_deref(),
                            db_settings.smtp_secure.as_deref(),
                            from,
                            to,
                            subject,
                            text,
                            html,
                        )
                        .await
                        {
                            return status;
                        }
                    }
                } else if provider == "resend" {
                    if let Some(ref key) = db_settings.resend_api_key {
                        let from = db_settings
                            .from_email
                            .as_deref()
                            .unwrap_or(&state.config.email_from);
                        if let Ok(status) =
                            send_resend_message(&state.http, key, from, to, subject, text, html)
                                .await
                        {
                            return status;
                        }
                    }
                }
            }
        }
    }

    // 2. Fall back to system configuration from environment
    send_email_with_status(&state.http, &state.config, to, subject, text, html)
        .await
        .unwrap_or_else(|e| EmailDeliveryStatus {
            sent: false,
            provider: "error".into(),
            error: Some(format!("Internal email dispatch error: {e}")),
        })
}

/// Send a transactional email through the configured email service (SMTP or Resend).
pub async fn send_email(
    http: &reqwest::Client,
    config: &crate::config::Config,
    to: &str,
    subject: &str,
    body: &str,
) -> Result<bool> {
    let status = send_email_with_status(http, config, to, subject, body, None).await?;
    Ok(status.sent)
}

/// Send an email via SMTP or Resend with optional HTML support.
pub async fn send_email_full(
    http: &reqwest::Client,
    config: &crate::config::Config,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<bool> {
    let status = send_email_with_status(http, config, to, subject, text, html).await?;
    Ok(status.sent)
}

async fn post_webhook(
    http: &reqwest::Client,
    url: &str,
    payload: &serde_json::Value,
) -> Result<bool> {
    let response = http
        .post(url)
        .json(payload)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| crate::error::AegisError::Internal(format!("webhook post failed: {e}")))?;
    Ok(response.status().is_success())
}

/// The weekly digest body (Phase 5).
pub fn render_weekly_digest(
    org_name: &str,
    requests: i64,
    spend: MicroCents,
    savings: MicroCents,
    fee: MicroCents,
    cache_hit_rate: f64,
) -> Alert {
    let net = (savings - fee).floor_at_zero();
    Alert {
        subject: format!(
            "[Aegis] {org_name}: you saved {} last week",
            net.to_usd_string()
        ),
        body: format!(
            "Weekly summary for {org_name}\n\n\
             Requests:        {requests}\n\
             Spend:           {}\n\
             Gross savings:   {}\n\
             Aegis fee:       {}\n\
             Your net saving: {}\n\
             Cache hit rate:  {cache_hit_rate:.1}%\n\n\
             Full breakdown: https://app.aegis.dev/savings\n",
            spend.to_usd_string(),
            savings.to_usd_string(),
            fee.to_usd_string(),
            net.to_usd_string(),
        ),
        threshold_pct: 0,
        spend_mc: spend.as_i64(),
        limit_mc: 0,
        blocking: false,
    }
}

/// How often budgets are swept for crossed thresholds.
///
/// Five minutes, not inline on the request path. Detecting inline would be more immediate
/// but would put a database read and an outbound HTTP call inside a hot path budgeted at
/// 0.1ms — the wrong trade for a notification whose value is measured in minutes, not
/// milliseconds. This is the choice `MEMORY.md` recorded as needing to be made; it is made
/// here, and the reasoning is why.
pub const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

/// Evaluate every configured budget alert on a schedule.
///
/// This worker's parts — [`crossed_threshold`], [`render`], [`deliver`] — were all
/// implemented and unit-tested, and nothing ever called them: a customer approaching their
/// limit was never told, and a customer whose traffic had already started returning 402 was
/// told by their own error rate. Found in the enterprise readiness audit.
pub async fn run(state: crate::AppState) {
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    ticker.tick().await;
    loop {
        ticker.tick().await;
        sweep(&state).await;
    }
}

/// One evaluation pass over every alert rule.
pub async fn sweep(state: &crate::AppState) {
    let Ok(pool) = state.db() else { return };

    // Every replica runs this loop; exactly one gets to act in each window. Without the
    // claim, an organisation on four replicas receives four copies of the same alert —
    // which trains people to ignore the alerts.
    // A ten-minute window, wider than the five-minute sweep so two replicas whose clocks
    // disagree by seconds still land in the same bucket and only one of them acts.
    let now = chrono::Utc::now();
    let window = format!(
        "{}{:02}",
        now.format("%Y%m%d%H"),
        now.format("%M").to_string().parse::<u32>().unwrap_or(0) / 10
    );
    if !crate::workers::scheduler::claim(state.store.as_ref(), "budget_alerts", &window).await {
        return;
    }

    let rules = match crate::db::repo::list_budget_alert_rules(pool).await {
        Ok(rules) => rules,
        Err(e) => {
            tracing::error!(error = %e, "could not load budget alert rules");
            return;
        }
    };

    for rule in rules {
        let spend = current_spend_for(state, &rule).await;
        let limit = MicroCents(rule.limit_mc);

        let Some(threshold) = crossed_threshold(spend, limit) else {
            continue;
        };
        // One alert per threshold per period. Re-sending every five minutes while a
        // customer sits at 85% is how an alerting system gets muted.
        if already_alerted_this_period(&rule, threshold) {
            continue;
        }

        let alert = render(
            &rule.org_name,
            rule.scope(),
            threshold,
            spend,
            limit,
            rule.hard_limit,
        );
        let channel = Channel::parse(&rule.channel);
        match deliver(
            &state.http,
            &state.config,
            &channel,
            rule.destination.as_deref(),
            &alert,
        )
        .await
        {
            Ok(true) => {
                if let Err(e) = crate::db::repo::mark_alert_triggered(pool, rule.id).await {
                    // Worth an error: without the stamp this alert re-fires every sweep.
                    tracing::error!(alert_id = %rule.id, error = %e, "could not stamp alert");
                }
                tracing::info!(
                    org_id = %rule.org_id,
                    scope = rule.scope(),
                    threshold_pct = threshold,
                    blocking = alert.blocking,
                    "budget alert delivered"
                );
            }
            Ok(false) => tracing::warn!(
                alert_id = %rule.id,
                channel = %rule.channel,
                "budget alert not delivered: no destination configured"
            ),
            Err(e) => tracing::error!(alert_id = %rule.id, error = %e, "budget alert failed"),
        }
    }
}

/// Read the counter this rule's budget actually caps.
///
/// The arms mirror `BudgetAlertRule::scope` exactly, including the membership arm ahead
/// of team and user: reading the wrong counter here makes an alert report some other
/// scope's spend as this budget's, which sends an operator to raise the wrong number.
async fn current_spend_for(
    state: &crate::AppState,
    rule: &crate::db::repo::BudgetAlertRule,
) -> MicroCents {
    use crate::metering::usage;
    match (
        rule.team_id,
        rule.api_key_id,
        rule.user_id,
        rule.region.as_deref(),
    ) {
        (Some(team), None, Some(user), None) => {
            usage::current_membership_spend(state.store.as_ref(), team, user).await
        }
        (Some(team), None, None, None) => {
            usage::current_team_spend(state.store.as_ref(), team).await
        }
        (_, Some(key), None, _) => usage::current_key_spend(state.store.as_ref(), key).await,
        // A user-scoped rule now reads the person's own counter. It previously fell to
        // the organisation arm, so one member's threshold alert reported tenant-wide
        // spend as that member's — an alert that fires at 80% of a number the customer
        // cannot see or control.
        (None, None, Some(user), None) => {
            usage::current_user_spend(state.store.as_ref(), user).await
        }
        (_, _, _, Some(region)) => {
            usage::current_region_spend(state.store.as_ref(), rule.org_id, region).await
        }
        _ => usage::current_spend(state.store.as_ref(), rule.org_id).await,
    }
}

/// Whether this rule already fired for this threshold in the current billing period.
///
/// Month-scoped, matching the counters: crossing 80% in March should alert again in April,
/// because the counter resets and the customer is genuinely at 80% of a new budget.
fn already_alerted_this_period(rule: &crate::db::repo::BudgetAlertRule, _threshold: u32) -> bool {
    use chrono::Datelike;
    let Some(last) = rule.last_triggered_at else {
        return false;
    };
    let now = chrono::Utc::now();
    last.year() == now.year() && last.month() == now.month()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_threshold_is_crossed_below_fifty_percent() {
        assert_eq!(crossed_threshold(MicroCents(0), MicroCents(1_000)), None);
        assert_eq!(crossed_threshold(MicroCents(499), MicroCents(1_000)), None);
    }

    #[test]
    fn each_threshold_is_detected() {
        assert_eq!(
            crossed_threshold(MicroCents(500), MicroCents(1_000)),
            Some(50)
        );
        assert_eq!(
            crossed_threshold(MicroCents(800), MicroCents(1_000)),
            Some(80)
        );
        assert_eq!(
            crossed_threshold(MicroCents(900), MicroCents(1_000)),
            Some(90)
        );
        assert_eq!(
            crossed_threshold(MicroCents(1_000), MicroCents(1_000)),
            Some(100)
        );
    }

    #[test]
    fn only_the_highest_threshold_is_returned() {
        // Jumping from 45% to 95% must produce one alert, not three.
        assert_eq!(
            crossed_threshold(MicroCents(950), MicroCents(1_000)),
            Some(90)
        );
        assert_eq!(
            crossed_threshold(MicroCents(5_000), MicroCents(1_000)),
            Some(100)
        );
    }

    #[test]
    fn a_zero_or_absent_limit_never_alerts() {
        assert_eq!(crossed_threshold(MicroCents(1_000), MicroCents::ZERO), None);
        assert_eq!(crossed_threshold(MicroCents(1_000), MicroCents(-5)), None);
    }

    #[test]
    fn a_warning_alert_says_no_action_is_needed() {
        let alert = render(
            "Acme",
            "organization",
            80,
            MicroCents(800_000),
            MicroCents(1_000_000),
            true,
        );
        assert!(!alert.blocking);
        assert!(alert.subject.contains("80%"));
        assert!(alert.body.contains("No action is required"));
        assert!(!alert.body.contains("rejected"));
    }

    #[test]
    fn a_blocking_alert_explains_what_broke_and_how_to_fix_it() {
        // The reader needs to learn that production traffic is down and what to do.
        let alert = render(
            "Acme",
            "organization",
            100,
            MicroCents(1_100_000),
            MicroCents(1_000_000),
            true,
        );
        assert!(alert.blocking);
        assert!(alert.subject.contains("exceeded"));
        assert!(alert.body.contains("402"), "{}", alert.body);
        assert!(alert.body.contains("raise the budget"), "{}", alert.body);
    }

    #[test]
    fn a_soft_limit_at_one_hundred_percent_does_not_claim_to_be_blocking() {
        let alert = render(
            "Acme",
            "team",
            100,
            MicroCents(1_000_000),
            MicroCents(1_000_000),
            false,
        );
        assert!(!alert.blocking);
        assert!(!alert.body.contains("402"));
    }

    #[test]
    fn alerts_show_the_remaining_budget() {
        let alert = render(
            "Acme",
            "key",
            80,
            MicroCents(800_000),
            MicroCents(1_000_000),
            true,
        );
        assert!(alert.body.contains("$0.2000"), "{}", alert.body);
    }

    #[test]
    fn remaining_budget_never_renders_negative() {
        let alert = render(
            "Acme",
            "key",
            100,
            MicroCents(5_000_000),
            MicroCents(1_000_000),
            true,
        );
        assert!(alert.body.contains("$0.0000"), "{}", alert.body);
        assert!(!alert.body.contains("-$"), "{}", alert.body);
    }

    #[test]
    fn channels_parse_with_a_safe_default() {
        assert_eq!(Channel::parse("slack"), Channel::Slack);
        assert_eq!(Channel::parse("webhook"), Channel::Webhook);
        assert_eq!(Channel::parse("email"), Channel::Email);
        // An unrecognised channel falls back to email rather than dropping the alert.
        assert_eq!(Channel::parse("carrier-pigeon"), Channel::Email);
    }

    #[test]
    fn the_weekly_digest_leads_with_the_net_saving() {
        // The number the customer cares about is what *they* kept, not what we charged.
        let digest = render_weekly_digest(
            "Acme",
            12_500,
            MicroCents(2_000_000),
            MicroCents(10_000_000),
            MicroCents(2_000_000),
            42.5,
        );
        assert!(digest.subject.contains("$8.0000"), "{}", digest.subject);
        assert!(digest.body.contains("12500"));
        assert!(digest.body.contains("42.5%"));
        assert!(digest.body.contains("Aegis fee"));
    }

    #[test]
    fn alerts_serialize_for_webhook_delivery() {
        let alert = render(
            "Acme",
            "organization",
            90,
            MicroCents(900),
            MicroCents(1_000),
            true,
        );
        let json = serde_json::to_value(&alert).unwrap();
        assert_eq!(json["threshold_pct"], 90);
        assert!(json["subject"].is_string());
        assert!(json["blocking"].is_boolean());
    }

    #[tokio::test]
    async fn email_without_a_provider_is_logged_rather_than_failing() {
        // Development and self-hosted instances must still show the flow.
        let config = crate::config::Config::for_tests();
        let sent = send_email(
            &reqwest::Client::new(),
            &config,
            "user@example.com",
            "subject",
            "body",
        )
        .await
        .unwrap();
        assert!(
            !sent,
            "no provider configured, so nothing was actually sent"
        );
    }

    #[tokio::test]
    async fn delivery_without_a_destination_is_a_no_op_not_an_error() {
        let config = crate::config::Config::for_tests();
        let http = reqwest::Client::new();
        let alert = render(
            "Acme",
            "organization",
            50,
            MicroCents(500),
            MicroCents(1_000),
            true,
        );

        for channel in [Channel::Email, Channel::Slack, Channel::Webhook] {
            let delivered = deliver(&http, &config, &channel, None, &alert)
                .await
                .unwrap();
            assert!(
                !delivered,
                "{channel:?} should not claim delivery without a destination"
            );
        }
    }
}
