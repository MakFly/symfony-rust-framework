# symfony-rust

Rust backend framework that keeps Symfony's conventions (kernel, compiled
service container, Doctrine-like persistence, Messenger, console, WebTestCase)
and moves their checks from runtime to compile time.

- Tracker: OpenTrack project SFR (team DEV). The project note
  "PRD : Symfony Rust, backend" is the product spec. Each story's acceptance
  checkboxes and "Dépendances" section are the contract.
- Backend only: no Twig, Form, AssetMapper or Symfony UX.
- No real users: no shims, no compatibility code, no migration of old formats.

## Stack

- Rust stable, edition 2024. Tokio, axum, tower.
- Persistence: sea-orm under a Doctrine-like layer (`#[entity]`,
  `Repository<T>`, explicit transactions, no Unit of Work). v0.1 databases:
  PostgreSQL and SQLite.
- Crate prefix `symfony`. Nothing is published to crates.io.

## Layout

Decided by the container spike (US-3.0, DEV-SFR-12); filled in once it lands.

## Checks

Run all three before calling a change done:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Rules

- Code, comments, commit messages and repo docs in English. OpenTrack text
  in French.
- Rust tests only: one focused test per acceptance criterion. Every
  compile-time promise ("ne compile pas") is a `trybuild` case whose
  `.stderr` freezes the message.
- Crates allowed without asking: tokio, axum, tower, tower-http, hyper, http,
  serde, serde_json, syn, quote, proc-macro2, thiserror, sea-orm,
  sea-orm-migration, clap, dotenvy, regex, tracing, tracing-subscriber,
  opentelemetry, opentelemetry-otlp, tracing-opentelemetry, reqwest, lettre,
  redis, lapin, aws-sdk-sqs, aws-sdk-sesv2, croner, argon2, password-hash,
  bcrypt, subtle, tower-sessions, uuid, trybuild, linkme or inventory, and one
  date crate. Any other crate needs the owner's approval first.
- Servers and workers run only inside tests, on an ephemeral port, and stop
  with the test. Never leave a process running.
- Never print a secret. `.env.local` and `.env.*.local` stay out of git.
- Branches: `feat/sfr-<number>-<slug>`, merged into `main` without rewriting
  history. No remote, no push.
- No em dash or en dash in any file or message.
