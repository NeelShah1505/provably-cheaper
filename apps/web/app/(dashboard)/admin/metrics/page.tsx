"use client";

import { useEffect, useState } from "react";
import { api, ApiError } from "@/lib/api";
import { Badge, Card, ErrorState, SectionHeader, Stat } from "@/components/ui";

interface SystemMetrics {
  uptime_seconds: number;
  region: string;
  requests_total: number;
  usage_events_total: number;
  gateway_overhead_p50_ms: number;
  gateway_overhead_p99_ms: number;
  key_cache_entries: number;
  database_pool: { size: number; idle: number };
  store_backend: string;
  degraded_providers: { provider: string; state: string }[];
  shared_key_providers: string[];
}

interface PricingSnapshot {
  count: number;
  unverified_count: number;
  loaded_at?: string;
  source?: string;
}

interface BanditArm {
  complexity_band: string;
  model: string;
  pulls: number;
  success_rate: number;
  established: boolean;
}

function formatUptime(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const days = Math.floor(hours / 24);
  if (days > 0) return `${days}d ${hours % 24}h`;
  if (hours > 0) return `${hours}h ${Math.floor((seconds % 3600) / 60)}m`;
  return `${Math.floor(seconds / 60)}m`;
}

/**
 * The three admin.rs endpoints that existed and had never had a dashboard page at all -
 * `/api/admin/metrics`, `/routing`, `/pricing` - wrapped in one screen. System health,
 * what the outcome bandit has learned, and the live pricing table's own provenance.
 */
export default function AdminMetricsPage() {
  const [metrics, setMetrics] = useState<SystemMetrics | null>(null);
  const [pricing, setPricing] = useState<PricingSnapshot | null>(null);
  const [arms, setArms] = useState<BanditArm[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    Promise.all([
      api.admin.metrics(),
      api.admin.pricingTable(),
      api.admin.routingIntelligence(),
    ])
      .then(([m, p, r]) => {
        setMetrics(m as unknown as SystemMetrics);
        setPricing(p as unknown as PricingSnapshot);
        setArms((r.arms as unknown as BanditArm[]) ?? []);
        setLoading(false);
      })
      .catch((caught: unknown) => {
        setError(
          caught instanceof ApiError ? caught.message : "Could not load system metrics.",
        );
        setLoading(false);
      });
  }, []);

  return (
    <>
      <SectionHeader
        eyebrow="Admin"
        title="System"
        description="Gateway health, the outcome bandit's learned preferences, and the live pricing table's own provenance."
      />

      {error && <ErrorState message={error} />}

      {loading ? (
        <Card className="p-10 text-center text-xs font-bold text-[var(--color-muted-light)]">
          Loading…
        </Card>
      ) : (
        metrics && (
          <>
            <div className="mb-6 grid gap-4 sm:grid-cols-4">
              <Stat label="Uptime" value={formatUptime(metrics.uptime_seconds)} />
              <Stat
                label="Requests served"
                value={metrics.requests_total.toLocaleString()}
              />
              <Stat
                label="Overhead p50 / p99"
                value={`${metrics.gateway_overhead_p50_ms.toFixed(2)} / ${metrics.gateway_overhead_p99_ms.toFixed(2)}ms`}
              />
              <Stat label="Region" value={metrics.region} />
            </div>

            <div className="mb-6 grid gap-4 sm:grid-cols-2">
              <Card className="p-4">
                <div className="mb-2 text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
                  Provider health
                </div>
                {metrics.degraded_providers.length === 0 ? (
                  <p className="text-xs font-medium text-[var(--color-positive)]">
                    All providers healthy.
                  </p>
                ) : (
                  <ul className="space-y-1.5">
                    {metrics.degraded_providers.map((p) => (
                      <li
                        key={p.provider}
                        className="flex items-center justify-between text-xs"
                      >
                        <span className="text-[var(--color-ink)]">{p.provider}</span>
                        <Badge tone="warn" size="sm">
                          {p.state}
                        </Badge>
                      </li>
                    ))}
                  </ul>
                )}
              </Card>
              <Card className="p-4">
                <div className="mb-2 text-xs font-bold uppercase tracking-wide text-[var(--color-muted-light)]">
                  Pricing table
                </div>
                {pricing && (
                  <p className="text-xs text-[var(--color-ink)]">
                    {pricing.count} models tracked
                    {pricing.unverified_count > 0 && (
                      <span className="ml-1.5 text-[var(--color-amber)]">
                        ({pricing.unverified_count} unverified)
                      </span>
                    )}
                  </p>
                )}
                <p className="mt-1 text-[11px] text-[var(--color-muted-light)]">
                  Store: {metrics.store_backend} · DB pool {metrics.database_pool.idle}/
                  {metrics.database_pool.size} idle
                </p>
              </Card>
            </div>

            <div>
              <h3 className="mb-3 text-sm font-bold text-[var(--color-ink)]">
                What the bandit has learned
              </h3>
              {arms.length === 0 ? (
                <p className="text-xs font-medium text-[var(--color-muted-light)]">
                  No established arms yet - needs real production traffic to learn from.
                </p>
              ) : (
                <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
                  {arms.map((arm) => (
                    <Card key={`${arm.complexity_band}-${arm.model}`} className="p-3">
                      <div className="flex items-center justify-between gap-2">
                        <span className="truncate text-xs font-bold text-[var(--color-ink)]">
                          {arm.model}
                        </span>
                        <Badge tone={arm.established ? "success" : "neutral"} size="sm">
                          {arm.complexity_band}
                        </Badge>
                      </div>
                      <div className="mt-1 text-[11px] text-[var(--color-muted-light)]">
                        {arm.pulls} pulls · {(arm.success_rate * 100).toFixed(0)}% success
                      </div>
                    </Card>
                  ))}
                </div>
              )}
            </div>
          </>
        )
      )}
    </>
  );
}
