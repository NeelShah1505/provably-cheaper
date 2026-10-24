# Project Member Access, Keys Governance & Top-Up, Exports, and Per-Person Usage Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix member project access and budget allocation consistency, overhaul the API Keys page layout with inline Reveal/Copy and Admin Pending Queue / direct Top-Up on existing keys, implement reliable CSV/JSON export across all reporting pages, and add per-person token utilization, budget exhaustion, and policy metrics to the Usage & Tokens view.

**Architecture:** 
- The client-side export utility `apps/web/lib/export.ts` provides RFC 4180-compliant CSV and formatted JSON download helpers using the native Blob API.
- The API Keys page (`apps/web/app/(dashboard)/keys/page.tsx`) reorganizes into role-specific panels: regular members see their assigned keys and a "Request Key / Top-Up" button, while admins/owners see the Pending Requests Queue with 1-click Approve/Reject and an inline "Edit / Top-Up" action on the budget column of the existing key (via `PUT /api/keys/:id`). The Reveal and Copy actions move directly into the Key column with a sticky Actions column.
- The Projects & People directory (`apps/web/app/(dashboard)/team/page.tsx`) displays an upfront "Your Projects" section, and `apps/web/app/(dashboard)/team/[id]/page.tsx` renders full project telemetry, roster, and personal allocation meters for all project members without displaying privileged administrative controls.
- The Usage & Tokens page (`apps/web/app/(dashboard)/usage/page.tsx`) integrates `api.analyticsMembers` to deliver a per-person breakdown table containing token volume, budget exhaustion percentage, and policy-routed requests for either the whole organisation or a specific project.

**Tech Stack:** Next.js 15, React 19, TypeScript, Tailwind CSS, Recharts, Axum (Rust), PostgreSQL (sqlx), Redis.
