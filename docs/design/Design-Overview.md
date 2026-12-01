# Trovato: Complete Design Document (v2.1)

**A content management system in Rust**

*February 2026 — Tag1 Consulting*

---

## What This Is

This document describes how to build Trovato, a content management system in Rust with a simple mental model, flexible content types, and composable plugins, on modern, high-performance foundations (Rust, WASM, Actor-like concurrency).

**Version 2.1** incorporates the Pooled Instantiation Model for WASM concurrency, a strict Render Tree pipeline to prevent XSS, Stage-based content staging from day one, and a structured DB API to prevent SQL injection from untrusted plugins.

The target audience is a developer who knows Rust and wants to understand how each piece of Trovato fits together under the hood.

## The Core Model

Everything is an item. A blog post is an item. A page is an item. A product listing is an item. Each item has a type, and you can add extra fields to any type. You can query those items using Gather, a visual SQL query builder for non-developers. Plugins can tap into any part of the system through taps. You can build complex sites without writing code.

## What We're Building

A Rust binary (the "Kernel") that:

- Serves HTTP via **Axum** with **Gander profiling** middleware
- Stores content in **PostgreSQL** using a hybrid relational/JSONB schema with **UUIDv7** primary keys
- Loads plugins as **WebAssembly (WASM)** binaries at runtime (no recompilation)
- Isolates plugin state **per-request** (Pooled Stores) to ensure thread safety
- Uses a **Render Tree** (JSON) pipeline to ensure alterability and security (no opaque HTML strings from plugins)
- Supports dynamic content types with custom fields
- Supports dynamic query building through Gather
- Supports **Stages** (content staging) natively
- Manages sessions via **Redis** for multi-server deployments
- Handles file uploads with pluggable storage backends (local/S3)
- Provides full-text search via PostgreSQL tsvector
- Includes categories for content categorization and hierarchical term organization

## What We're Not Building (Yet)

- A visual UI for Gather configuration (we build the query engine; the UI is a later project)
- Multilingual support
- A migration tool from existing legacy databases (design sketched in Section 17; implementation deferred)
- Draft/published workflow *logic* (the Stage schema supports it, but complex moderation UIs are deferred)
- Revision moderation and approval queues
- Search across *draft* stages (Search is Live-only for MVP)
- CSS/JS aggregation (handle at reverse proxy or build tool level)

---

## Architecture Overview

```
┌─────────────────────────────────────────────┐
│                  NGINX / HAProxy            │
│              (Load Balancer)                │
└──────────────┬──────────────────────────────┘
               │
    ┌──────────▼──────────┐
    │   Rust Binary        │  ◄── The "Kernel"
    │   (Axum + Tokio)     │
    │                      │
    │  ┌────────────────┐  │
    │  │ Profiler        │  │  ◄── Gander Middleware
    │  └────────────────┘  │
    │  ┌────────────────┐  │
    │  │ Tap Dispatcher │  │  ◄── Manages Pooled WASM Stores
    │  └────────────────┘  │
    │  ┌────────────────┐  │
    │  │ Render Engine   │  │  ◄── JSON Render Tree → Tera Templates
    │  └────────────────┘  │
    │  ┌────────────────┐  │
    │  │ Record System   │  │  ◄── Item/User CRUD + Stages
    │  └────────────────┘  │
    │  ┌────────────────┐  │
    │  │ Query Builder   │  │  ◄── Gather engine (SeaQuery)
    │  └────────────────┘  │
    │  ┌────────────────┐  │
    │  │ Theme Engine    │  │  ◄── Tera templates + suggestions
    │  └────────────────┘  │
    │  ┌────────────────┐  │
    │  │ Router          │  │  ◄── Static + dynamic path resolution
    │  └────────────────┘  │
    └──────┬─────────┬─────┘
           │         │
    ┌──────▼───┐ ┌───▼──────┐
    │ Postgres │ │  Redis   │
    │          │ │          │
    │ - Users  │ │ - Sessions│
    │ - Items  │ │ - Cache   │
    │ - Config │ │ - Locks   │
    │ - Search │ │ - Queues  │
    └──────────┘ └──────────┘

    ┌───────────────────┐
    │  File Storage      │
    │  (Local / S3)      │
    └───────────────────┘
```

**Key Design Rule 1:** The Rust binary holds no persistent state. All state lives in Postgres or Redis. This means you can run multiple instances behind a load balancer without session affinity.

**Key Design Rule 2:** Plugins are untrusted. They interact with the Kernel only through the WASM Interface Type (WIT) boundary.

**Key Design Rule 3:** No opaque HTML strings from plugins. Plugins return structured JSON (Render Elements); the Kernel handles rendering and sanitization.

---

## Detailed Design Documents

This design is split into focused documents for easier navigation:

- [Web Layer & Sessions](Design-Web-Layer.md) — HTTP routing, middleware, sessions, authentication (Sections 1-2)
- [Plugin & Tap System](Design-Plugin-System.md) — WASM plugin loading, tap dispatch, SDK (Sections 3-4)
- [Render Tree & Forms](Design-Render-Theme.md) — JSON render pipeline, Form API (Sections 5, 10)
- [Content Model](Design-Content-Model.md) — Items, fields, stages, revisions, categories (Sections 6-8)
- [Gather Query Engine](Design-Query-Engine.md) — Dynamic query builder (Section 9)
- [Infrastructure](Design-Infrastructure.md) — Files, cron, search, caching, error handling (Sections 11-15)
- [Project Meta](Design-Project-Meta.md) — Benchmarks, migration, project structure, dependencies, roadmap, decisions, gaps (Sections 16-23)
- [Plugin SDK Spec](Design-Plugin-SDK.md) — Types, macros, host functions, WIT interface, mutation model, complete examples
- [Terminology](Terminology.md) — A glossary of Trovato's terms
