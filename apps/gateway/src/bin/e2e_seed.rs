//! Browser end-to-end fixture: give an organisation a BYOK provider credential that points
//! at a local fake provider, so a Playwright journey can make a real inference request
//! through the real gateway without a provider key or any spend.
//!
//! It deliberately skips the dashboard's SSRF check (`middleware::ssrf_guard`), which
//! rightly refuses `http://127.0.0.1` — and that is exactly why it refuses to run unless
//! `AEGIS_ENV=dev` **and** the database is a dedicated test database (its name must
//! contain `e2e` or `test`). It is never built into the gateway image.
//!
//! ```text
//! AEGIS_ENV=dev DATABASE_URL=postgres://…/aegis_e2e \
//!   cargo run --bin e2e_seed -- <owner-email> <provider> <base-url>
//! ```
//!
//! Prints the organisation id; never the key.

use aegis_gateway::config::{Config, Environment};
use aegis_gateway::crypto;
use aegis_gateway::db::{pool, repo};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [email, provider, base_url] = args.as_slice() else {
        return Err("usage: e2e_seed <owner-email> <provider> <base-url>".into());
    };

    if Environment::from_env()? != Environment::Dev {
        return Err("refusing to run outside AEGIS_ENV=dev".into());
    }
    let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let database = database_url
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    if !(database.contains("e2e") || database.contains("test")) {
        return Err(format!(
            "refusing to write a test credential into `{database}`: the database name must \
             contain `e2e` or `test`"
        )
        .into());
    }

    let config = Config::from_env()?;
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await?;
    pool::migrate(&db).await?;

    let user = repo::find_user_by_email(&db, email)
        .await?
        .ok_or("no user with that email")?;
    let org = repo::list_orgs_for_user(&db, user.id)
        .await?
        .into_iter()
        .next()
        .ok_or("that user belongs to no organisation")?;

    let api_key = "sk-e2e-fake-provider-key";
    let encrypted = crypto::encrypt(&config.master_key, api_key.as_bytes())?;
    repo::create_credential(
        &db,
        org.id,
        provider,
        &encrypted,
        Some("...-key"),
        Some(base_url),
        Some("e2e fake provider"),
        true,
    )
    .await?;
    println!("{}", org.id);
    Ok(())
}
