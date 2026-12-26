//! Axum Cloud is an all-in-one web framework built on
//! [Axum](https://crates.io/crates/axum).
//!
//! Axum and Tokio are always enabled and re-exported here for convenience.
//! Modules are behind cargo features (the `all` feature enables everything):
//!
//! - `state` (default) — `GlobalState` and
//!   `ServerHandle`.
//! - `logger` (default) — `LoggerBuilder` built on
//!   `tracing-subscriber` and `tracing-appender`; also re-exports `tracing`.
//! - `memorydb` (default) — object-safe `MemoryDB` trait with an
//!   in-process backend; the `redis` feature adds a Redis backend.
//! - `i18n` (default, enables `request` and `state`) — `Locale`, the
//!   `t!` macro and the compile-time `i18n!` loader built on `rust-i18n-support`.
//! - `request` (default) — per-request `Extension` with start time,
//!   language, real IP and trace id; `Middleware::apply`
//!   also installs the router state.
//! - `traceid` (default) — generates a UUID trace id in `request::Middleware` and
//!   propagates it through request/response headers; re-exports `tower-http`.
//! - `response` — uniform `Response` types; `response-json`
//!   (default) adds `JsonResponse` with automatic i18n message
//!   translation; `response-build` (default) generates response enums from YAML files in build.rs.
//! - `config-yaml` (default; `config-json` / `config-toml` optional) — re-exports the
//!   `config` crate and stores `config::Config` in `GlobalState`.
//! - `csrf` (default, enables `router`) — double-submit CSRF middleware and the
//!   declarative `router` with per-route `Checker` auth guards.
//! - `security` (default) — `SecurityHeader` middleware
//!   adding security response headers.
//! - `session` (default) — session middleware built on `tower-sessions` and stored in
//!   `MemoryDB`, installed automatically by
//!   `request::Middleware::apply`.
//! - `utils` (default) — `is_unique`, `is_default`, random string helpers and `restart`.
//! - `macros` (default) — `#[axum_cloud::main]`, a `main` attribute running on the
//!   re-exported Tokio runtime.
//! - `rustls` — re-exports `axum-server` and adds
//!   `App::bind_rustls` for TLS serving.
//! - `serde` (default) — enables serde support for types such as `Locale`
//!   and `request::Extension`.
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(any(feature = "memorydb", feature = "router"))]
pub use async_trait::async_trait;
pub use axum;
#[cfg(feature = "macros")]
pub use axum_cloud_codegen::main;
#[cfg(feature = "rustls")]
pub use axum_server;
#[cfg(any(feature = "logger", feature = "request", feature = "state"))]
pub use chrono;
#[cfg(feature = "config")]
pub use config;
#[cfg(feature = "router")]
pub use router::build_router;
pub use tokio;
#[cfg(feature = "traceid")]
pub use tower_http;
#[cfg(feature = "logger")]
pub use tracing;

#[cfg(feature = "csrf")]
mod cookie;
#[cfg(feature = "csrf")]
pub mod csrf;
#[cfg(feature = "i18n")]
pub mod i18n;
#[cfg(feature = "logger")]
pub mod logger;
#[cfg(feature = "memorydb")]
pub mod memorydb;
#[cfg(feature = "request")]
pub mod request;
#[cfg(feature = "response")]
pub mod response;
#[cfg(feature = "response-build")]
pub mod response_build;
#[cfg(feature = "router")]
pub mod router;
#[cfg(feature = "security")]
pub mod security;
#[cfg(feature = "session")]
pub mod session;
#[cfg(feature = "state")]
pub mod state;
#[cfg(feature = "utils")]
pub mod utils;
