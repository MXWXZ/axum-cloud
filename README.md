# axum-cloud

[![crates.io](https://img.shields.io/crates/v/axum-cloud?label=crates.io&style=flat-square)](https://crates.io/crates/axum-cloud)
[![docs.rs](https://img.shields.io/docsrs/axum-cloud?style=flat-square)](https://docs.rs/axum-cloud/latest)
![license](https://img.shields.io/badge/license-MIT-blue?style=flat-square)

**English** | [简体中文](README_CN.md)

Axum Cloud is an all-in-one web framework built on [Axum](https://crates.io/crates/axum).

## Installation

```toml
[dependencies]
axum-cloud = "0.1"
```

Requires Rust 1.95 or newer. `axum` and `tokio` are always enabled and re-exported; every other module is behind a cargo feature, so you can enable only what you need or combine it with other libraries. `all` enables every feature (`default` + `redis` + `rustls`). `build_router` and `chrono` are also re-exported at the crate root.

```toml
axum-cloud = { version = "0.1", default-features = false, features = [
    "logger", "state", "request", "response-json", "security",
] }
```

## Features

| Feature | Default | Description |
| --- | --- | --- |
| [logger](#logger) | yes | Logging on `tracing-subscriber` + `tracing-appender` with color/JSON output, non-blocking writes and rolling files |
| [i18n](#i18n) | yes | Compile-time locale loading, `t!` and response translation (enables `state`, `request`) |
| [config](#config) | via `config-yaml` | Re-exported `config` crate |
| `config-yaml` / `config-json` / `config-toml` | YAML only | Configuration file formats |
| [security](#security) | yes | Security response header middleware |
| [state](#state) | yes | `GlobalState` and `ServerHandle` |
| [request](#request) | yes | Per-request `Extension` (language, real IP, trace id) and `Middleware` |
| [traceid](#traceid) | yes | Generates/propagates trace ids inside `request::Middleware`; re-exports `tower-http` |
| [auth](#auth) | yes | `Checker` auth guards and `build_router` (feature `router`) |
| [csrf](#csrf) | yes | Double-submit CSRF validation (enables `router`) |
| [memorydb](#memorydb) | yes | Key-value abstraction and in-process backend |
| [redis](#redis) | no | Redis backend for `memorydb` |
| [session](#session) | yes | Sessions on `tower-sessions`, stored in `memorydb` |
| [response](#response) | via `response-json` | Uniform `Response` type |
| `response-json` | yes | JSON response `JsonResponse` (enables `response`) |
| `response-build` | yes | Generates response enums from YAML in `build.rs` |
| `serde` | yes | Enables serde for `Locale`, `request::Extension`, etc. |
| [macros](#macros) | yes | `#[axum_cloud::main]` attribute macro on the re-exported Tokio runtime |
| [utils](#utils) | yes | Uniqueness/default checks, random strings, `restart` |
| [rustls](#rustls) | no | TLS support via `App::bind_rustls` (re-exports `axum-server`) |
| `all` | no | Enables every feature (`default` + `redis` + `rustls`) |

## Quick start

```rust
use axum_cloud::{
    axum::{Router, routing::get},
    logger::LoggerBuilder,
    state::GlobalState,
};

async fn hello() -> &'static str {
    "Hello world!"
}

#[axum_cloud::main]
async fn main() {
    let _guard = LoggerBuilder::new().start();

    let state = GlobalState::default().build();

    let router = Router::new().route("/", get(hello));
    let app = axum_cloud::request::Middleware::new()
        .state(state)
        .apply(router);

    let server = app.bind("127.0.0.1:3000").await.unwrap();
    server.start().await.unwrap();
}
```

The full demo (logger, i18n, memorydb, response codegen, auth, CSRF, compression, security headers and shutdown) lives in [example](example/).

## Guides

### state
`GlobalState` is the shared application state; `.build()` wraps it in an `Arc<GlobalState>` used as the axum router state:

```rust
GlobalState {
    memorydb: Arc<dyn MemoryDB>,                // feature `memorydb`
    logger: Option<Logger>,                     // feature `logger`
    locale: Locale,                             // feature `i18n`
    config: config::Config,                     // feature `config`
    server: ServerHandle,                       // always present
}
.build()    // -> Arc<GlobalState>
```

A complete construction example:

```rust
let state = GlobalState {
    memorydb: Arc::new(DefaultBackend::new()),
    locale: Locale::new("en-US").add_locale(i18n!("locales")),
    server: ServerHandle::default(),
}
.build();
```

Omitted fields can be filled with `..Default::default()`: the defaults are an unbounded `DefaultBackend::new()` and `Locale::new("en-US")`.

`ServerHandle` manages the server lifecycle:
- `start(server)` records the start time and waits for the server to finish; it accepts `IntoFuture<Output = io::Result<()>>`, so `axum::serve(...)` can be passed directly
- `stop(graceful)` updates the state and broadcasts the stop signal; `shutdown_signal()` returns the future for `axum::serve(...).with_graceful_shutdown(...)`
- `running`, `start_time` and `stop_time` are public `parking_lot::RwLock` fields

`state::App` and `state::Server` wrap binding, `ConnectInfo`-enabled serving, graceful shutdown and `ServerHandle` state updates (`request::Middleware::apply` returns an `App`):

```rust
let app = request::Middleware::new().state(state).apply(router);
let server = app.bind("127.0.0.1:3000").await?; // or app.serve(listener)
server.start().await?;                          // blocks until state.server.stop(...)
// With the `rustls` feature: app.bind_rustls(addr, rustls_config).await?
```

- `App::layer(...)` attaches more Tower layers; `App::router()` / `App::into_router()` return the underlying router and `App::state()` returns the shared state
- `App::with_ctrl_c(true)` enables termination signal handling (off by default): the first Ctrl-C (and `SIGTERM` on Unix) requests a graceful stop (`stop(true)`), and a second signal during shutdown forces an immediate stop (`stop(false)`)
- `Server::local_addr()` returns the bound address (useful for logging or tests)
- The peer address is exposed automatically through axum's `ConnectInfo<SocketAddr>` for `request::Middleware`
- See [rustls](#rustls) for TLS

### logger
The logging facade is [tracing](https://crates.io/crates/tracing) (re-exported as `axum_cloud::tracing`), with output backed by `tracing-subscriber` and `tracing-appender`.

```rust
use axum_cloud::logger::LoggerBuilder;
use axum_cloud::tracing::{self, Level};

let _guard = LoggerBuilder::new()
    .level(Level::DEBUG)
    .filename()
    .line_number()
    .start();
tracing::info!("server started");
```

- Colored output at `INFO` by default; `WARN`/`ERROR` go to stderr and the rest to stdout, written through non-blocking worker threads
- Keep `LoggerGuard` alive: dropping it flushes remaining logs and stops the logger threads; `logger::flush()` drains and stops logging for process-exit paths such as `fatal!`
- Message text and field/span values are escaped for control characters before output, preventing forged log lines and terminal control sequence injection; `logger::escape_control` is available
- Fatal macros: `fatal!`, `unwrap_fatal!`, `expect_fatal!`

Builder options:

| Method | Description |
| --- | --- |
| `level(Level)` | Maximum log level, defaults to `INFO` |
| `json()` | Use JSON output instead of the colored format |
| `filename()` / `line_number()` | Record file / line number |
| `ansi(bool)` | Enable or disable ANSI colors on the console (enabled by default) |
| `file(dir, prefix)` | Also write rolling files (non-blocking, no colors) |
| `rotation(Rotation)` | File rotation interval, defaults to `Rotation::DAILY` |
| `max_log_files(n)` | Maximum number of rolling files to keep, `0` means unlimited |


To customize filtering or output, call `LoggerBuilder::layers()` to get the configured default layer and stack additional `tracing_subscriber` layers on top; `tracing_subscriber` and `tracing_appender` are re-exported from `axum_cloud::logger`:

```rust
use axum_cloud::{
    logger::{
        LoggerBuilder,
        tracing_subscriber::{self, EnvFilter, Layer, fmt, layer::SubscriberExt},
    },
    tracing::{self, Level},
};

let (default_layer, guard) = LoggerBuilder::new().level(Level::TRACE).layers();
let subscriber = tracing_subscriber::registry()
    .with(default_layer)
    .with(
        fmt::layer()
            .json()
            .with_writer(my_writer) // any MakeWriter
            .with_filter(EnvFilter::new("info,my_app=debug")),
    );
tracing::subscriber::set_global_default(subscriber).unwrap();
// keep `guard` alive; dropping it flushes and stops the writer threads
```

- `LoggerBuilder::start()` is equivalent to `tracing_subscriber::registry().with(layers).init()`
- The default layer already applies the `level(...)` filter, so outer filters can only narrow it further; set `.level(Level::TRACE)` if `EnvFilter` should control the level entirely
- Keep `guard` alive; `logger::flush()` drains and stops all non-blocking writer threads

### i18n
i18n uses [rust-i18n](https://crates.io/crates/rust-i18n)'s `rust-i18n-support` to load locale files at compile time.

Locale files are YAML/JSON/TOML named by locale (e.g. `locales/en-US.yml`) and support `%{name}` placeholders:

```yaml
hello.world: Hello world.
hello.name: Hello %{name}.
```

`i18n!` loads locale files at compile time from the given path (relative to `CARGO_MANIFEST_DIR`):

```rust
use axum_cloud::i18n::{Locale, i18n};

let locale = Locale::new("en-US").add_locale(i18n!("locales"));
```

Use `t!` to translate; fallback order: requested locale → default locale → key itself:

```rust
use axum_cloud::{map, t};

t!(locale, "hello.world")                          // default locale
t!(locale, "hello.world", "zh-CN")                 // explicit locale
t!(locale, "hello.name", name = "MEME")            // with variables
t!(locale, "hello.name", "zh-CN", name = "MEME")   // both
```

Placeholder replacement is a single pass over `%{name}`, so `%{...}` inside replacement values is not substituted again. `map!{"key" => "value"}` creates a `BTreeMap`.

If a locale file changes without triggering a rebuild, touch a source file or run `cargo clean -p <pkg>`. With the `serde` feature, `Locale` supports serialization.

### security
Middleware that adds security response headers:

```rust
use axum_cloud::security::SecurityHeader;

let app = app.layer(SecurityHeader::default().build());
```

`SecurityHeader` is intentionally **not** part of `request::Middleware`: different routes or route groups may need different policies (e.g. a stricter CSP for APIs, or different `X-Frame-Options` for page routes). It is a regular Tower layer, so it can be applied globally or configured per nested router / route group (headers already present on the response are kept):

```rust
let mut api_header = SecurityHeader::default();
api_header.content_security_policy = "default-src 'none'".to_owned();
let api = Router::new()
    .route("/ping", get(|| async { "pong" }))
    .layer(api_header.build());

let app = Router::new()
    .route("/", get(|| async { "page" }))
    .nest("/api", api)
    .layer(SecurityHeader::default().build());
```

Default response headers:

```text
X-Content-Type-Options: nosniff
Referrer-Policy: strict-origin-when-cross-origin
X-Frame-Options: DENY
Cross-Origin-Opener-Policy: same-origin
Content-Security-Policy: default-src 'none'; script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'
```

A handler can override individual response headers (the middleware only fills in missing ones); 404/500 responses also get the headers.

Enable HSTS on HTTPS deployments:

```rust
let mut header = SecurityHeader::default();
header.set_default_hsts(); // max-age=31536000; includeSubDomains; preload
let app = app.layer(header.build());
```

HSTS is disabled by default: sending it over plain HTTP would lock clients out of the site. Only enable it on HTTPS deployments, and only use `preload` once you are ready for the domain to be added to browser preload lists. `try_build()` returns an error for invalid header values; `build()` panics.

### memorydb
`MemoryDB` is an object-safe async key-value trait, shared as `Arc<dyn MemoryDB>` throughout the framework for sessions, rate limits, counters, etc. Values are strings and TTLs are millisecond-precision `Duration`s. Methods: `set`, `get`, `get_del`, `get_ex`, `set_ex`, `del`, `rename`, `expire`, `flush`, `keys`, `dels`, `ttl`, `incr_by`, `incr`, `decr`, `decr_by`.

In-process backend `DefaultBackend`:

```rust
use axum_cloud::memorydb::default::DefaultBackend;

let db = DefaultBackend::new()
    .max_entries(Some(100_000))
    .max_bytes(Some(64 * 1024 * 1024))
    .entry_evict_ratio(0.1)
    .bytes_evict_ratio(0.1)
    .evict_expired_only(false);
```

**The default memorydb is only for demo purposes; performance is not guaranteed.**

`DefaultBackend::new()` is **unbounded**: entries stay in memory until they expire or are overwritten. Any deployment reachable by untrusted clients must configure `max_entries` and/or `max_bytes`, otherwise clients can keep writing until memory is exhausted. `max_bytes` only counts logical payload (`key.len() + value.len()`), not allocation overhead, so setting `max_entries` as well is recommended.

- `max_entries` is checked only when inserting a new key; overwrites are not limited by entry count; `max_bytes` applies to every write
- When a limit is exceeded, eviction reclaims a batch (10% of the limit by default; tune with `entry_evict_ratio` / `bytes_evict_ratio`)
- Expired entries are evicted first, then TTL entries shortest-TTL first; entries without a TTL are never evicted
- A single entry larger than `max_bytes` returns `EntryTooLarge`
- `evict_expired_only(true)` reclaims expired entries only and never evicts others

### redis
Redis can be used as another memorydb backend (feature `redis`); the connection reconnects automatically.

```rust
use axum_cloud::memorydb::redis::RedisBackend;

RedisBackend::new("redis://user:pass@127.0.0.1:6379/0").await.unwrap();
```

`keys` uses `SCAN` instead of `KEYS`; `flush` runs `FLUSHDB` (clears the selected database).

### session
Sessions are built on [tower-sessions](https://crates.io/crates/tower-sessions); `MemorySessionStore` stores them in the framework's `MemoryDB` (both `default` and `redis` backends work). With the `session` feature, `request::Middleware::apply` installs the session middleware automatically using `state.memorydb`, and handlers extract `Session` directly:

```rust
use axum_cloud::{
    axum::{Router, routing::get},
    request,
    session::Session,
    state::GlobalState,
};

async fn handler(session: Session) -> String {
    let count = session.get::<u32>("count").await.unwrap().unwrap_or(0) + 1;
    session.insert("count", count).await.unwrap();
    format!("count={count}")
}

let state = GlobalState::default().build();
let router = Router::new().route("/", get(handler));
let app = request::Middleware::new()
    .state(state)
    .apply(router);
```

It can also be used standalone: `session::layer(memorydb)` returns a `SessionManagerLayer<MemorySessionStore>` that can be attached with `.layer(...)`.

- Cookie defaults: name `id`, `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`. The cookie holds the plaintext session id (no cookie encryption); session data lives in `MemoryDB` under the `session:` key prefix with a TTL
- `request::Middleware::apply` defaults to `Secure = true`; customize any tower-sessions option with `.session_config(|layer| layer.with_secure(false).with_name("sid").with_expiry(...))` (`with_name`, `with_expiry`, `with_always_save`, `with_path`, `with_domain`, ...). For a custom store (e.g. a key prefix), pass a fully configured layer with `.session_layer(session::layer(memorydb).with_name("sid"))`
- Expiry uses tower-sessions' `Expiry`: configure a global TTL with `SessionManagerLayer::with_expiry(Expiry::OnInactivity(Duration::days(7)))`; `with_always_save(true)` refreshes sliding expiry on every request
- **Per-session custom expiry**: use `SessionExt::set_ttl` (equivalent to `session.set_expiry(Some(Expiry::OnInactivity(ttl)))`); the storage TTL and cookie `Max-Age` use it the next time the session is saved:

```rust
use axum_cloud::session::{Duration, Session, SessionExt};

async fn login(session: Session) {
    session.set_ttl(Duration::milliseconds(30_000));
    session.insert("user", "alice").await.unwrap();
}
```

  The override applies on each save, so set it again on later requests if the custom TTL must persist (or use the global `with_expiry`); `Expiry::AtDateTime` is available for absolute expiry
- Persistence is managed by tower-sessions: unchanged sessions are not written back and get no new cookie; `session.flush()` deletes the server state and clears the cookie; `session.cycle_id()` rotates the session id while keeping data (prevents session fixation)
- Duplicate session cookies follow tower-sessions / tower-cookies default behavior; corrupt or expired stored records are treated as no session

### config
Uses the [config](https://crates.io/crates/config) crate, re-exported as `axum_cloud::config`. Load a configuration and store it in `GlobalState.config`.

Formats are controlled by features:
- `config-yaml` (default): YAML
- `config-json`: JSON
- `config-toml`: TOML

```rust
use axum_cloud::config::{Config, File};
use serde::Deserialize;

#[derive(Deserialize, Debug)]
struct Setting {
    debug: Option<bool>,
    sub: SubSetting,
}

#[derive(Deserialize, Debug)]
struct SubSetting {
    priority: u32,
    key: String,
}

let cfg = Config::builder()
    .add_source(File::with_name("setting.yml"))
    .build()?;
let setting: Setting = cfg.clone().try_deserialize()?;

let state = GlobalState {
    config: cfg,
    ..Default::default()
}
.build();
```

`Config::builder()` supports merging multiple sources (`config::File`, `config::Environment`, ...); typed validation can use ecosystem crates such as `serde` and `validator`. See `setting.yml` and the `/config` route in [example](example/).

### auth
Auth is implemented by a `Checker`: return `Ok(())` to allow the request, or `Err(Response)` to reject it (the response is returned to the client as-is):

```rust
use std::sync::Arc;

use axum_cloud::{
    async_trait,
    axum::{extract::Request, http::StatusCode, response::{IntoResponse, Response}},
    router::{self, CSRFType, Checker, Router as ApiRouter},
};

struct AuthChecker {
    need_admin: bool,
}

#[async_trait]
impl Checker for AuthChecker {
    async fn check(&self, req: &mut Request) -> Result<(), Response> {
        let is_admin = req
            .uri()
            .query()
            .is_some_and(|q| q.split('&').any(|p| p == "is_admin=1"));
        if is_admin || !self.need_admin {
            Ok(())
        } else {
            Err((StatusCode::FORBIDDEN, "permission denied").into_response())
        }
    }
}
```

Each route is a `Router` entry with a path, an axum `MethodRouter`, an optional checker and (with feature `csrf`) a CSRF level:

```rust
ApiRouter {
    path: String::from("/admin"),
    route: get(admin_page),
    checker: Some(Arc::new(AuthChecker { need_admin: true })),
    csrf: CSRFType::Disabled,
}
```

Use `build_router` to build an axum `Router` and mount it under `/api`:

```rust
let api = router::build_router(
    vec![
        ApiRouter { path: "/guest".into(), route: get(guest_page), checker: None, csrf: CSRFType::Disabled },
        ApiRouter { path: "/admin".into(), route: get(admin_page), checker: Some(Arc::new(AuthChecker { need_admin: true })), csrf: CSRFType::Disabled },
    ],
    csrf, // feature `csrf`
);
let app = app.nest("/api", api);
```

- Routes with an empty `path` are skipped
- Multiple methods on the same path are merged by axum's `MethodRouter`; wrong methods automatically return 405 + `Allow`
- The auth checker always runs before CSRF
- Axum routes `HEAD` to the `GET` handler, so `HEAD` goes through auth/CSRF too
- Without the `csrf` feature, `build_router(routes)` takes no CSRF middleware

### request
Provides per-request extension data. `request::Middleware` (a Tower layer) inserts an `Arc<Extension>` into request extensions:

```rust
pub struct Extension {
    pub start_time: DateTime<Utc>,
    #[cfg(feature = "i18n")]
    pub lang: String,
    #[cfg(feature = "traceid")]
    pub trace_id: String,
    pub real_ip: SocketAddr,
}
```

Extract it in handlers with `axum::Extension<Arc<axum_cloud::request::Extension>>`.

```rust
let app = request::Middleware::new()
    .real_ip(|req| /* parse the real IP from trusted proxy headers */)
    .lang(|req| /* return a language or None */)
    .state(state.clone())   // feature `state`: fallback/translation + router state
    .apply(router);
```

- `real_ip`: defaults to the peer address from axum's `ConnectInfo<SocketAddr>` (serve with `app.into_make_service_with_connect_info::<SocketAddr>()`), falling back to `0.0.0.0:0`. Forwarding headers such as `X-Real-IP` / `X-Forwarded-For` are not trusted by default; read them in the callback only when behind a trusted reverse proxy
- `lang` (feature `i18n`): defaults to `get_lang`, which parses only `Accept-Language` (highest q-factor; `*`, all-zero or malformed headers yield `None`); `None` falls back to `state.locale.default` (when state is set) or `"en-US"`
- `.state(state)` (feature `state`): supplies the `GlobalState` used for language fallback and automatic response translation
- `.apply(router)` (feature `state`): equivalent to `router.layer(self).with_state(state)`, applying the middleware and installing the router state in one step; panics if `.state(...)` was not called

### response
Provides uniform response types. With `i18n`, messages are translated automatically; with `response-json`, `JsonResponse` serializes the body as JSON.

Construct responses from a response code (see `response-build`) or a raw HTTP status code:

```rust
use axum_cloud::{
    axum::http::StatusCode,
    response::JsonResponse,
};

JsonResponse::new(GeneralResponse::Ok)                              // 200 + business code/message
JsonResponse::new(GeneralResponse::Ok).data(...)                    // with data
JsonResponse::new(GeneralResponse::Ok).builder(|b| { ... })         // add/modify headers
JsonResponse::created(GeneralResponse::Ok, "/item/1")               // 201 + Location
JsonResponse::new_code(StatusCode::OK).message("hello")             // raw status code
JsonResponse::redirect(StatusCode::FOUND, "/login")                 // 3xx + Location
```

Shortcuts: `Response::no_content()` (204), `Response::bad_request(msg)`, `Response::forbidden()`, `Response::not_found()`; `Response::file(name, bytes)` returns a file download (`application/octet-stream` + `Content-Disposition: attachment`).

With `response-json`:

```rust
let data = map! {
    "key1" => "value1",
    "key2" => "value2"
};
JsonResponse::new(GeneralResponse::Ok).json(data)
```

- 2xx success body: `{"code": ..., "message": ..., "data": ...}` (`204` has no body and no JSON headers)
- Non-2xx responses ignore `code`/`data` and send the plain-text message (empty message → empty body, no Content-Type)
- Handlers can return `RspResult<T>`; `ResponseError` wraps arbitrary standard errors and returns a 500 whose plain-text body is the error's `Display` output
- Invalid headers inserted by `builder` callbacks (including invalid `Location`) return a 500 with the plain-text body `invalid response header` instead of panicking; an invalid `Response::file` name likewise returns a 500 with `invalid file name`
- Automatic message translation only applies to 2xx success responses; `i18n_message_with(&locale, lang)` is available for explicit translation

### response-build
Generate Rust enums from YAML response codes in `build.rs` (feature `response-build`):

1. Create response YAML files, one enum per file (e.g. `response/example.yml` → `ExampleResponse`); each entry is `name: {code, message}` where `message` is an i18n key:

```yaml
Ok:
  code: 0
  message: "response.ok"
```

2. Generate source in `build.rs` (add `response-build` as a build dependency):

```rust
use axum_cloud::response_build::generate_response;

fn main() {
    println!("cargo:rerun-if-changed=response");
    generate_response("", "response", "response.rs").unwrap();
}
```

3. Include the generated file (enums implement `ResponseCodeTrait` automatically):

```rust
include!(concat!(env!("OUT_DIR"), "/response.rs"));
```

See the [example](example/) for a complete setup.

### traceid
With feature `traceid`, `request::Middleware` assigns and propagates a trace id for every request automatically; no extra `tower-http` layers are needed.

- If the request already carries a `tower_http::request_id::RequestId` extension (e.g. inserted by an outer `SetRequestIdLayer`), that value is reused
- Otherwise a fresh UUID is generated and any client-supplied trace header is overwritten (client trace ids are not trusted by default)
- The id is exposed in `Extension.trace_id` and copied to the response header (default `x-request-id`); a header set by the handler is preserved
- Customize the header name with `.trace_header(HeaderName)`

```rust
let app = request::Middleware::new()
    .trace_header(axum_cloud::axum::http::HeaderName::from_static("x-trace-id"))
    .apply(router);
```

To reuse an upstream trace id behind a trusted proxy, explicitly add `tower_http::request_id::SetRequestIdLayer` outside `request::Middleware` (it writes the request header into the `RequestId` extension, which `request::Middleware` reuses).

### csrf
Protects against CSRF using the [double submit cookie](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html#alternative-using-a-double-submit-cookie-pattern) pattern.

The token is stored in a cookie and must be echoed in a header (or a query parameter, generally only for WebSocket). The framework only performs the transport-level double-submit check; whether a matching token is actually valid for the user (e.g. bound to the session) is application logic to implement in the `checker` callback. CSRF is checked after auth.

Duplicated or empty CSRF cookies, headers and query parameters are all rejected; a duplicated or non-UTF-8 header never falls back to the query parameter; tokens are compared in constant time. `Param` puts the token in the URL where it can leak via `Referer`, logs and browser history — prefer `Header`; a `__Host-` cookie prefix and rotating tokens after authentication are recommended.

Configure the enforcement level per route via `Router.csrf`:
- `CSRFType::Header` / `CSRFType::Param`: check all [unsafe](https://developer.mozilla.org/en-US/docs/Glossary/Safe/HTTP) methods; `Param` also accepts the token in the query
- `CSRFType::ForceHeader` / `CSRFType::ForceParam`: check every method, including safe ones
- `CSRFType::Disabled`: never check this route

`Param` and `ForceParam` are usually only used for WebSocket.

```rust
let csrf = csrf::Middleware::new(
    String::from("CSRF_TOKEN"),     // csrf cookie
    String::from("X-CSRF-Token"),   // csrf header/param
    // The checker is where the application validates the token (e.g. binds it to the session)
    |req, token| async move { Ok(true) },
);
```

A failed double-submit check returns `400 Bad Request` (`CSRF check failed`); the checker returning `Ok(false)` also returns 400, while `Err(Response)` is returned as-is.

### macros
Feature `macros` (default) provides `#[axum_cloud::main]`, equivalent to `#[axum_cloud::tokio::main(crate = "axum_cloud::tokio")]`. The runtime comes from the re-exported `axum_cloud::tokio`, so crates using this macro do not need a direct `tokio` dependency:

```rust
#[axum_cloud::main]
async fn main() {
    let server = app.bind("127.0.0.1:3000").await.unwrap();
    server.start().await.unwrap();
}
```

### utils
General-purpose helpers (feature `utils`):

- `is_unique(iter)`: checks whether all items of an iterator are unique
- `is_default(&t)`: checks whether a value equals `Default::default()`
- `rand_string(n)`: random string of length `n` (`[a-zA-Z0-9]`)
- `rand_string_hex(n)`: random hex string of length `n` (`[a-f0-9]`), generated from random bytes and truncated
- `rand_string_all(n)`: random printable ASCII string of length `n` (`!` to `~`)
- `restart()`: spawns a new process from the current executable with the same command-line arguments (inheriting environment, stdio and working directory) and returns `Child`; the caller should then exit

```rust
use axum_cloud::utils::{rand_string, rand_string_hex};

let token = rand_string(32);
let id = rand_string_hex(16);
```

### rustls
Feature `rustls` (off by default, included in `all`) adds TLS serving on [axum-server](https://crates.io/crates/axum-server) and re-exports it as `axum_cloud::axum_server`. Use `App::bind_rustls`:

```rust
use axum_cloud::{
    axum_server::tls_rustls::RustlsConfig,
    request,
    state::GlobalState,
};

let state = GlobalState::default().build();
let app = request::Middleware::new().state(state).apply(router);

let config = RustlsConfig::from_pem_file("cert.pem", "key.pem").await?;
let server = app.bind_rustls("0.0.0.0:3000", config).await?;
server.start().await?;
```

- `RustlsConfig` supports `from_pem` / `from_pem_file`, `from_der`, SNI certificates (`from_sni_pem_files`) and runtime reloads (`reload_from_pem_file`, ...)
- `bind_rustls` returns the same `state::Server` as `bind`: `local_addr()`, `ConnectInfo<SocketAddr>` peer addresses, `ServerHandle` start/stop state and graceful shutdown via `state.server.stop(...)` all behave the same
- Enable `set_default_hsts()` from [security](#security) as appropriate when serving HTTPS

## Development

```bash
cargo clippy --workspace --all-features --all-targets -- -D clippy::all
cargo fmt --all -- --check
cargo test --workspace                 # default features
cargo test --workspace --all-features  # includes redis tests (ignored by default)
cargo test --workspace --all-features -- --ignored  # needs Redis on 127.0.0.1:6379
cargo doc --workspace --no-deps --all-features
```

## License

This project is licensed under the MIT License.
