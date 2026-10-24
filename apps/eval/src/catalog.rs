//! Dump the seed model catalogue: what the router can choose between, at what price.

use aegis_gateway::metering::pricing::PricingTable;
use anyhow::Result;

pub fn run() -> Result<()> {
    let table = PricingTable::with_seed_data();
    let mut rows: Vec<_> = table.all().filter(|m| m.is_active).collect();
    rows.sort_by(|a, b| a.model_id.cmp(&b.model_id));
    println!("model_id\ttier\tin_usd_mtok\tout_usd_mtok\tcontext\ttools\tvision\tchat");
    for m in rows {
        println!(
            "{}\t{}\t{:.3}\t{:.3}\t{}\t{}\t{}\t{}",
            m.model_id,
            m.tier.as_str(),
            usd(m.input_per_mtok.as_i64()),
            usd(m.output_per_mtok.as_i64()),
            m.context_window,
            m.supports_tools,
            m.supports_vision,
            m.supports_chat
        );
    }
    Ok(())
}

/// Micro-cents to US dollars, for display only. 1 USD = 100 cents = 1,000,000 micro-cents.
pub fn usd(micro_cents: i64) -> f64 {
    micro_cents as f64 / 1_000_000.0
}
