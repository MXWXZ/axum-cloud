# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Repo overview

Rust workspace (edition 2024, MSRV 1.95, resolver 3) with three members:

- `axum-cloud/` — the library crate: an all-in-one web framework built on Axum, split into cargo-feature-gated modules.
- `axum-cloud-codegen/` — proc-macro crate: `#[axum_cloud::main]` and the compile-time `i18n!` macro.
- `example/` — `axum-cloud-example`, a full demo app (`main.rs`, `build.rs`, `locales/`, `response/`, `setting.yml`). Not published.

`README.md` / `README_CN.md` are the user-facing documentation and must stay in sync with behavior/feature changes. `CHANGELOG.md` uses `# <version>` headings (required by the release workflow).

## Commands

Run from the repo root:

```bash
make check        # cargo clippy --workspace --all-features --all-targets -- -D warnings && cargo fmt --all -- --check
make test         # cargo test --workspace --all-features -- --skip _redis   (no external services)
make test_dev     # needs Redis on 127.0.0.1:6379: all tests, then --lib -- --ignored (the _redis cases)
make doc          # RUSTDOCFLAGS="--cfg docsrs" cargo +nightly doc --workspace --no-deps --all-features --open
```

Other useful invocations:

```bash
cargo test -p axum-cloud --all-features --lib <module>::tests::<name>    # single test
cargo test -p axum-cloud --all-features --lib memorydb::interface::tests::test_normal_redis -- --ignored  # one Redis test
cargo run -p axum-cloud-example                                          # run the demo on 127.0.0.1:3000
cargo check -p axum-cloud-example
cargo hack check -p axum-cloud -p axum-cloud-codegen --each-feature --no-dev-deps  # feature-combination check (CI)
RUSTDOCFLAGS="--cfg docsrs -D warnings" cargo doc --workspace --no-deps --all-features
```

CI (`.github/workflows/ci.yml`) runs exactly: `make check`, `make test_dev` (with a redis:7 service), `cargo check --workspace --all-features` on Rust 1.95, `cargo hack check ... --each-feature --no-dev-deps`, the nightly docs build, and `cargo check -p axum-cloud-example`. Release (`.github/workflows/release.yml`) triggers on `v*` tags and requires the tag to equal the crate version and `# <version>` to exist in `CHANGELOG.md`.

## Architecture

### Feature-gated modules

`axum-cloud/src/lib.rs` re-exports `axum` and `tokio` unconditionally and conditionally re-exports `async_trait`, `chrono`, `config`, `tower_http`, `tracing`, `axum_server`, and `router::build_router`. Every other module is compiled only under its cargo feature; `all = default + redis + config-json + config-toml + rustls`. Feature interdependencies are declared in `axum-cloud/Cargo.toml` (`i18n` → `request + state`, `csrf` → `router`, `response-json` → `response + serde`, `session` → `memorydb`, `rustls` → `state`, etc.).

Rules when touching code:
- Gate every module item and its tests with `#[cfg(feature = "...")]` (tests inside modules are feature-gated individually too).
- A new feature must compile standalone (CI runs `cargo hack --each-feature`), so avoid depending on another feature's items unless the feature list pulls it in.
- Macro exports live at the crate root (`t!`, `map!`, `fatal!`, `unwrap_fatal!`, `expect_fatal!`), but modules (`i18n`, `logger`, `response`, ...) are the namespaced API.

### Request pipeline

`request::Middleware` is a Tower `Layer` (`MiddlewareService`) that, per request:
1. Assigns/reuses a trace id (`traceid` feature): reuses a `tower_http::request_id::RequestId` extension if an outer layer set one, otherwise generates a UUID via `MakeRequestUuid` and overwrites the client-supplied header; copies it to the response header (default `x-request-id`) unless the handler set one.
2. Builds `Arc<request::Extension>` (`start_time`, `lang`, `trace_id`, `real_ip`) and inserts it into request extensions. Defaults: `real_ip` from `ConnectInfo<SocketAddr>` (forwarding headers deliberately untrusted), `lang` from `Accept-Language` parsed by `get_lang`, falling back to `state.locale.default` or `"en-US"`.
3. When `.state(...)` was set and `i18n` is enabled, wraps the inner future in `i18n::scope(state, lang, fut)` — a `tokio::task_local!` holding `(Arc<GlobalState>, lang)` that `response` reads later for automatic message translation.

`Middleware::apply(router)` requires `.state(...)` (panics otherwise). It composes the session layer (`session::layer(state.memorydb)` customized by `.session_config(...)`, or an explicit `.session_layer(...)`), then the request middleware layer, then `Router::with_state`, returning `state::App`. `SecurityHeader` is intentionally **not** installed by `apply` — it is an independent layer so routes/route groups can configure different policies.

### State, server lifecycle

`GlobalState` holds `memorydb: Arc<dyn MemoryDB>`, `locale`, `config`, and `server: ServerHandle` (all feature-gated except `server`). `.build()` wraps it in `Arc<GlobalState>` for axum `State`. `state::App` pairs a `Router` and the `Arc<GlobalState>` (`layer`, `bind`, `serve`, `bind_rustls`). `Server::start` serves with `into_make_service_with_connect_info::<SocketAddr>()` and graceful shutdown from `ServerHandle::shutdown_signal()`. `ServerHandle` owns a `tokio::sync::watch` stop signal: `stop(true)` sends `Graceful` (lets `axum::serve` drain in-flight requests), `stop(false)` sends `Force` (drops the server future); `running`/`start_time`/`stop_time` are public `parking_lot::RwLock` fields.

### i18n and response translation

- `axum_cloud_codegen::i18n!("locales")` (proc macro, `i18n` feature) loads all locale files under `CARGO_MANIFEST_DIR/<path>` at compile time via `rust-i18n-support`, flattens them to `"locale.key" => "text"` entries, and expands to `axum_cloud::map![...]` for `Locale::add_locale`.
- `t!` expands to `Locale::translate` (lookup: requested locale → default locale → key) plus single-pass `%{name}` placeholder replacement (`i18n::replace_placeholders`).
- `response::Response<T>` carries `http_code`, business `code`, `message`, optional `data`, a list of `ResponseBuilderFn` header callbacks, and `translate`. On `IntoResponse` for `JsonResponse` (`Response<serde_json::Value>`, `response-json` feature): 2xx sends `{"code","message","data"}` JSON with the message translated via `i18n::translate` (task-local scope); 204 has no body/headers; non-2xx ignores `code`/`data` and sends the plain-text message (or empty body). `ResponseError`/`RspResult<T>` and invalid header values inserted by builder callbacks (including `Location` and `Response::file` names) deliberately produce an **opaque 500** — never leak details or panic.
- `ResponseCodeTrait` is implemented by generated enums or hand-written ones.

### response-build codegen

`response_build::generate_response(import_prefix, input, output)` is called from a crate's `build.rs` (build-dependency on `axum-cloud` with `default-features = false, features = ["response-build"]`). It walks `input` YAML files (`name: {code, message}` entries; `message` is an i18n key), emits one `{Stem}Response` enum per file implementing `ResponseCodeTrait`, formatted with `prettyplease`, into `OUT_DIR/<output>`; the crate does `include!(concat!(env!("OUT_DIR"), "/response.rs"))`. See `example/build.rs` + `example/src/main.rs`.

### Auth, router, CSRF

- `router::build_router(routes, csrf_middleware)` (with `csrf` feature; `build_router(routes)` without) takes `Vec<router::Router>` entries (`path`, `MethodRouter`, `checker: Option<Arc<dyn Checker>>`, `csrf: CSRFType`) and attaches each route with `route_layer(RouteGuard)`. `Checker::check(&mut Request) -> Result<(), Response>` runs first, then the per-route CSRF check. Empty `path` entries are skipped.
- `csrf::Middleware` implements double-submit cookie validation: cookie must equal the header (or query param for `Param`/`ForceParam`), duplicates/empty values/malformed values are rejected, comparison uses `subtle::ConstantTimeEq`. After the transport-level check it calls the user `checker(req, token)` (given a bodyless request clone via `clone_request_without_body`) for application-level validation. `cookie::unique_cookie` is the shared single-cookie extractor.
- `CSRFType` semantics: `Header`/`Param` check unsafe methods only; `ForceHeader`/`ForceParam` check all methods; `Disabled` skips (but auth still runs). `Param` modes are for WebSocket handshakes.

### MemoryDB and sessions

- `MemoryDB` (`memorydb/interface.rs`) is an object-safe `#[async_trait]` key-value trait with string values and millisecond TTLs, shared as `Arc<dyn MemoryDB>` (sessions, counters, ...). Shared helpers (`ttl_millis`, `pattern`, `parse_integer`, `now_millis`) live in `interface.rs` so the built-in backends accept/reject identical inputs; new backends must match Redis semantics (e.g. canonical decimal integers only for `incr_by`).
- Backends: `DefaultBackend` (in-memory `HashMap` behind `RwLock`, optional `max_entries`/`max_bytes` with batch eviction, expired-first then shortest-TTL; documented as demo-grade and unbounded by default) and `RedisBackend` (feature `redis`, `ConnectionManager` auto-reconnect, `SCAN` for `keys`, `FLUSHDB` for `flush`).
- Conformance tests are the `backend_test!` macro in `memorydb/interface.rs`: each `test_*` body runs against `DefaultBackend` and, under `redis`, a `test_*_redis` twin marked `#[ignore = "requires a Redis server on 127.0.0.1:6379"]`. Add both when adding behavior. `make test` skips `_redis`; `make test_dev` runs the ignored ones.
- `session::MemorySessionStore` implements `tower_sessions::SessionStore` by serializing records as JSON to `{prefix}{session_id}` (default prefix `session:`) in `MemoryDB` with TTL derived from `expiry_date`. `session::layer(memorydb)` builds a `SessionManagerLayer` (name `id`, `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`; secure default is overridden in the example via `.session_config(|layer| layer.with_secure(false))`). `SessionExt::set_ttl` maps to `set_expiry(Some(Expiry::OnInactivity(ttl)))`. Corrupt stored records load as no session.

### Logger and security

- `logger::LoggerBuilder` builds `tracing_subscriber` fmt layers (colored custom `ConsoleFormat`/`SpanFields`, or JSON) plus optional rolling file layer; output goes through `tracing_appender::non_blocking` workers (`WARN`/`ERROR` to stderr, rest to stdout; files never colored). Worker guards are stored in a global `static GUARDS`; dropping `LoggerGuard` or calling `logger::flush()` drains and stops the worker threads (no output after flush — `fatal!` relies on this before `exit(1)`). Log message/field/span values are escaped with `escape_control` to prevent log forging and terminal escape injection.
- `SecurityHeader::build()` / `try_build()` returns a Tower layer that inserts security headers only when absent on the response (handlers can override); HSTS is opt-in via `set_default_hsts()`. `build()` panics on invalid header values; `try_build()` returns the error.

### Codegen crate

`axum-cloud-codegen` is a `proc-macro` crate. `main` expands to `#[axum_cloud::tokio::main(crate = "axum_cloud::tokio")]` (helper kept on `proc_macro2` types so it can be unit tested). The `i18n` proc macro lives behind the `i18n` feature and is parsed/generated in `src/i18n.rs`; `axum-cloud` enables it through its own `i18n` feature.

## Test conventions

- Tests are inline `#[cfg(test)] mod tests` in each module (the only separate fixture is `axum-cloud-codegen/tests/locales/`). Router-level tests use `tower::ServiceExt::oneshot` in-process; server tests bind `127.0.0.1:0` and use `local_addr()`.
- Because of `--all-features` in CI, tests guard feature-specific assertions with `#[cfg(feature = "...")]` rather than relying on defaults.
- Docs are built with `-D warnings` and `--cfg docsrs`; keep `#[cfg_attr(docsrs, feature(doc_cfg))]` and `#[cfg_attr(feature = "serde", ...)]` derives consistent with the crate conventions.
