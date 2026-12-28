# axum-cloud

[![crates.io](https://img.shields.io/crates/v/axum-cloud?label=crates.io&style=flat-square)](https://crates.io/crates/axum-cloud)
[![docs.rs](https://img.shields.io/docsrs/axum-cloud?style=flat-square)](https://docs.rs/axum-cloud/latest)
![license](https://img.shields.io/badge/license-MIT-blue?style=flat-square)

[English](README.md) | **简体中文**

Axum Cloud 是一个基于 [Axum](https://crates.io/crates/axum) 的全功能 Web 框架。

## 安装

```toml
[dependencies]
axum-cloud = "0.1"
```

需要 Rust 1.95 或更高版本。`axum` 和 `tokio` 始终启用并重新导出；其余模块都由 cargo feature 控制，可以只启用需要的部分或与其他库组合使用。`all` 会启用全部 feature（`default` + `redis` + `rustls`）。`build_router` 与 `chrono` 同时在 crate 根重导出。

```toml
axum-cloud = { version = "0.1", default-features = false, features = [
    "logger", "state", "request", "response-json", "security",
] }
```

## 功能

| Feature | 默认 | 说明 |
| --- | --- | --- |
| [logger](#logger) | 是 | 基于 `tracing-subscriber` + `tracing-appender` 的日志，支持彩色和 JSON 输出、非阻塞写入、滚动文件 |
| [i18n](#i18n) | 是 | 编译期加载语言文件、`t!`、响应翻译（自动启用 `state`、`request`） |
| [config](#config) | 随 `config-yaml` | 重新导出的 `config` crate |
| `config-yaml` / `config-json` / `config-toml` | 仅 YAML | 配置文件格式 |
| [security](#security) | 是 | 安全响应头中间件 |
| [state](#state) | 是 | `GlobalState` 和 `ServerHandle` |
| [request](#request) | 是 | 请求级 `Extension`（语言、真实 IP、trace id）和 `Middleware` |
| [traceid](#traceid) | 是 | 在 `request::Middleware` 中生成/透传 trace id，重导出 `tower-http` |
| [auth](#auth) | 是 | `Checker` 鉴权与 `build_router`（feature `router`） |
| [csrf](#csrf) | 是 | 双提交 CSRF 校验（自动启用 `router`） |
| [memorydb](#memorydb) | 是 | 键值抽象与进程内后端 |
| [redis](#redis) | 否 | `memorydb` 的 Redis 后端 |
| [session](#session) | 是 | 基于 `tower-sessions` 的会话，存储走 `memorydb` |
| [response](#response) | 随 `response-json` | 统一 `Response` 类型 |
| `response-json` | 是 | JSON 响应 `JsonResponse`（自动启用 `response`） |
| `response-build` | 是 | 在 `build.rs` 中把 YAML 生成为响应枚举 |
| `serde` | 是 | 为 `Locale`、`request::Extension` 等启用 serde |
| [macros](#macros) | 是 | `#[axum_cloud::main]` 属性宏（基于重新导出的 Tokio runtime） |
| [utils](#utils) | 是 | 唯一性/默认值判断、随机字符串、`restart` |
| [rustls](#rustls) | 否 | TLS 支持（`App::bind_rustls`，重导出 `axum-server`） |
| `all` | 否 | 启用全部 feature（`default` + `redis` + `rustls`） |

## 快速开始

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

完整的日志、i18n、memorydb、响应码生成、鉴权、CSRF、压缩、安全头与 shutdown 示例见 [example](example/)。

## 指南

### state
`GlobalState` 是共享的应用状态，调用 `.build()` 得到 `Arc<GlobalState>`，作为 axum router state 使用：

```rust
GlobalState {
    memorydb: Arc<dyn MemoryDB>,                // feature `memorydb`
    logger: Option<Logger>,                     // feature `logger`
    locale: Locale,                             // feature `i18n`
    config: config::Config,                     // feature `config`
    server: ServerHandle,                       // 始终存在
}
.build()    // -> Arc<GlobalState>
```

完整构造示例：

```rust
let state = GlobalState {
    memorydb: Arc::new(DefaultBackend::new()),
    locale: Locale::new("en-US").add_locale(i18n!("locales")),
    server: ServerHandle::default(),
}
.build();
```

也可以使用 `..Default::default()`：未显式提供的字段默认使用无上限的 `DefaultBackend::new()` 与 `Locale::new("en-US")`。

`ServerHandle` 管理服务器生命周期：
- `start(server)`：记录启动时间并等待服务器结束；接受 `IntoFuture<Output = io::Result<()>>`，可直接传入 `axum::serve(...)`
- `stop(graceful)`：更新状态并发送停止信号；`shutdown_signal()` 返回给 `axum::serve(...).with_graceful_shutdown(...)` 使用的 future
- `running`、`start_time`、`stop_time` 为 `parking_lot::RwLock` 公开字段

`state::App` 和 `state::Server` 封装了绑定监听、支持 `ConnectInfo` 的 serve、优雅关闭与 `ServerHandle` 状态维护（`request::Middleware::apply` 会返回 `App`）：

```rust
let app = request::Middleware::new().state(state).apply(router);
let server = app.bind("127.0.0.1:3000").await?; // 或 app.serve(listener)
server.start().await?;                          // 阻塞直到 state.server.stop(...)
// 启用 `rustls` feature 时：app.bind_rustls(addr, rustls_config).await?
```

- `App::layer(...)` 可继续追加 Tower layer，`App::router()` / `App::into_router()` 可取回底层 router，`App::state()` 返回共享 state
- `App::with_ctrl_c(true)` 开启终止信号处理（默认关闭）：第一次 Ctrl-C（Unix 下还包括 `SIGTERM`）触发优雅停机（`stop(true)`），停机过程中再次收到信号触发强制停止（`stop(false)`）
- `Server::local_addr()` 返回实际监听地址（便于自行记录日志或测试）
- 请求对端地址自动通过 `ConnectInfo<SocketAddr>` 提供给 `request::Middleware`
- TLS 见 [rustls](#rustls)

### logger
日志门面使用 [tracing](https://crates.io/crates/tracing)（通过 `axum_cloud::tracing` 重新导出），输出基于 `tracing-subscriber` 和 `tracing-appender`。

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

- 默认彩色输出、`INFO` 级别；`WARN`/`ERROR` 写入 stderr，其他级别写入 stdout；通过非阻塞 worker 线程写入
- 必须让 `LoggerGuard` 存活：它在 drop 时会刷新剩余日志并停止日志线程；`logger::flush()` 会排空并停止日志，供 `fatal!` 等进程退出路径使用
- 消息文本和字段/span 值在输出前会转义控制字符，防止日志行伪造和终端控制序列注入；`logger::escape_control` 可自行调用
- Fatal 宏：`fatal!`、`unwrap_fatal!`、`expect_fatal!`

Builder 选项：

| 方法 | 说明 |
| --- | --- |
| `level(Level)` | 最大日志级别，默认 `INFO` |
| `json()` | 使用 JSON 输出代替彩色格式 |
| `filename()` / `line_number()` | 记录文件/行号 |
| `ansi(bool)` | 开启或关闭控制台 ANSI 颜色，默认开启 |
| `file(dir, prefix)` | 同时写入滚动文件（非阻塞，不带颜色） |
| `rotation(Rotation)` | 文件滚动周期，默认 `Rotation::DAILY` |
| `max_log_files(n)` | 最多保留的日志文件数，`0` 表示不限制 |


需要自定义过滤或输出时，用 `LoggerBuilder::layers()` 获取已配置好的默认 layer，再叠加自己的 `tracing_subscriber` layer；`tracing_subscriber` 与 `tracing_appender` 已从 `axum_cloud::logger` 重导出：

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
            .with_writer(my_writer) // 任意 MakeWriter
            .with_filter(EnvFilter::new("info,my_app=debug")),
    );
tracing::subscriber::set_global_default(subscriber).unwrap();
// 保持 guard 存活，drop 时 flush 并停止写入线程
```

- `LoggerBuilder::start()` 等价于 `tracing_subscriber::registry().with(layers).init()`
- 默认 layer 已经应用 `level(...)` 的过滤，外层 filter 只能进一步收窄；需要完全交给 `EnvFilter` 控制时设置 `.level(Level::TRACE)`
- `guard` 必须保持存活；`logger::flush()` 会排空并停止所有非阻塞写入线程

### i18n
i18n 使用 [rust-i18n](https://crates.io/crates/rust-i18n) 的 `rust-i18n-support` 在编译期加载语言文件。

语言文件是按 locale 命名的 YAML/JSON/TOML（例如 `locales/en-US.yml`），支持 `%{name}` 占位符：

```yaml
hello.world: Hello world.
hello.name: Hello %{name}.
```

`i18n!` 在编译期按给定路径加载语言文件（路径相对 `CARGO_MANIFEST_DIR`）：

```rust
use axum_cloud::i18n::{Locale, i18n};

let locale = Locale::new("en-US").add_locale(i18n!("locales"));
```

使用 `t!` 翻译，回退顺序为：请求语言 → 默认语言 → key 本身：

```rust
use axum_cloud::{map, t};

t!(locale, "hello.world")                          // 默认语言
t!(locale, "hello.world", "zh-CN")                 // 指定语言
t!(locale, "hello.name", name = "MEME")            // 变量
t!(locale, "hello.name", "zh-CN", name = "MEME")   // 两者同时
```

变量替换对 `%{name}` 单遍扫描，替换值中的 `%{...}` 不会被二次替换。`map!{"key" => "value"}` 用于创建 `BTreeMap`。

修改语言文件后若 Cargo 未触发重新编译，touch 源文件或执行 `cargo clean -p <pkg>`。启用 `serde` feature 时 `Locale` 支持 serde 序列化。

### security
添加安全响应头的中间件：

```rust
use axum_cloud::security::SecurityHeader;

let app = app.layer(SecurityHeader::default().build());
```

`SecurityHeader` 故意不放进 `request::Middleware`：不同路由/路由组可能需要不同的安全策略（例如 API 使用更严格的 CSP，页面路由需要不同的 `X-Frame-Options`）。它是普通 Tower layer，可以全局挂载，也可以通过嵌套 router 或 `route_layer` 为不同路由组分别配置（已有的响应头优先，不会被覆盖）：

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

默认响应头：

```text
X-Content-Type-Options: nosniff
Referrer-Policy: strict-origin-when-cross-origin
X-Frame-Options: DENY
Cross-Origin-Opener-Policy: same-origin
Content-Security-Policy: default-src 'none'; script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'
```

handler 可以在响应上覆盖单独的响应头（中间件只补充缺失的头）；404/500 响应也会带上安全头。

使用 HTTPS 时启用 HSTS：

```rust
let mut header = SecurityHeader::default();
header.set_default_hsts(); // max-age=31536000; includeSubDomains; preload
let app = app.layer(header.build());
```

HSTS 默认关闭：在纯 HTTP 上发送会让客户端无法再访问站点。只在 HTTPS 部署中启用；`preload` 要等确认域名需要加入浏览器预加载列表后再使用。`try_build()` 在 header 值非法时返回错误，`build()` 直接 panic。

### memorydb
`MemoryDB` 是对象安全的 async KV trait，框架内统一以 `Arc<dyn MemoryDB>` 共享，用于会话、限流、计数器等场景。值为字符串，TTL 为毫秒精度 `Duration`。支持 `set`、`get`、`get_del`、`get_ex`、`set_ex`、`del`、`rename`、`expire`、`flush`、`keys`、`dels`、`ttl`、`incr_by`、`incr`、`decr`、`decr_by`。

进程内后端 `DefaultBackend`：

```rust
use axum_cloud::memorydb::default::DefaultBackend;

let db = DefaultBackend::new()
    .max_entries(Some(100_000))
    .max_bytes(Some(64 * 1024 * 1024))
    .entry_evict_ratio(0.1)
    .bytes_evict_ratio(0.1)
    .evict_expired_only(false);
```

**默认 memorydb 仅用于演示，不保证性能。**

`DefaultBackend::new()` 是**无上限**的：条目会一直留在内存中，直到过期或被覆盖。任何面向不可信客户端的部署都必须配置 `max_entries` 和/或 `max_bytes`，否则客户端可以不断写入直到内存耗尽。`max_bytes` 只统计逻辑负载 `key.len() + value.len()`，不包含分配开销，建议同时设置 `max_entries`。

- `max_entries` 只在写入新 key 时检查，覆盖写不受条目数限制；`max_bytes` 对所有写入生效
- 超限时按比例批量淘汰（默认每次回收上限的 10%，可通过 `entry_evict_ratio` / `bytes_evict_ratio` 调整）
- 先淘汰已过期条目，再按 TTL 从短到长淘汰带 TTL 的条目；没有 TTL 的条目永不淘汰
- 单条超过 `max_bytes` 时直接返回 `EntryTooLarge`
- `evict_expired_only(true)` 只回收过期条目，其他条目始终不淘汰

### redis
Redis 可以作为另一个 memorydb 后端（feature `redis`），连接会自动重连。

```rust
use axum_cloud::memorydb::redis::RedisBackend;

RedisBackend::new("redis://user:pass@127.0.0.1:6379/0").await.unwrap();
```

`keys` 使用 `SCAN` 而非 `KEYS`；`flush` 会执行 `FLUSHDB`（清空当前数据库）。

### session
会话基于 [tower-sessions](https://crates.io/crates/tower-sessions)，存储通过 `MemorySessionStore` 使用本框架的 `MemoryDB`（`default` 与 `redis` 后端均可）。启用 `session` feature 时，`request::Middleware::apply` 会使用 `state.memorydb` 自动挂载 session 中间件，handler 中直接使用 `Session` 提取器：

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

也可以脱离 `request::Middleware` 单独使用：`session::layer(memorydb)` 返回 `SessionManagerLayer<MemorySessionStore>`，直接 `.layer(...)` 挂载。

- 默认 cookie 名 `id`、`HttpOnly`、`Secure`、`SameSite=Lax`、`Path=/`；cookie 内容为明文 session id（不加密），session 数据保存在 `MemoryDB` 中（key 前缀 `session:`，值带过期 TTL）
- `request::Middleware::apply` 默认 `Secure = true`，可用 `.session_config(|layer| layer.with_secure(false).with_name("sid").with_expiry(...))` 配置任意 tower-sessions 参数（`with_name`、`with_expiry`、`with_always_save`、`with_path`、`with_domain` 等）；需要自定义存储（如 key 前缀）时可使用 `.session_layer(session::layer(memorydb).with_name("sid"))` 直接传入完整配置的 layer
- 过期策略使用 tower-sessions 的 `Expiry`：`SessionManagerLayer::with_expiry(Expiry::OnInactivity(Duration::days(7)))` 设置全局 TTL；`with_always_save(true)` 在每次请求时刷新滑动过期
- **单个会话自定义过期时间**：使用 `SessionExt::set_ttl`（等价于 `session.set_expiry(Some(Expiry::OnInactivity(ttl)))`），存储 TTL 与 cookie `Max-Age` 在下一次保存会话时生效：

```rust
use axum_cloud::session::{Duration, Session, SessionExt};

async fn login(session: Session) {
    session.set_ttl(Duration::milliseconds(30_000));
    session.insert("user", "alice").await.unwrap();
}
```

  该覆盖在每次保存会话时应用，若后续请求仍需保持自定义 TTL 请在对应请求中重新设置（或使用全局 `with_expiry`）；需要绝对过期时间可使用 `Expiry::AtDateTime`
- 会话持久化时机由 tower-sessions 管理：未修改的会话不会写回也不会重新下发 cookie；`session.flush()` 删除服务端状态并清除 cookie；`session.cycle_id()` 轮换 session id 并保留数据（防会话固定）
- 重复的 session cookie 沿用 tower-sessions / tower-cookies 的默认行为；存储中损坏或已过期的记录视为无会话

### config
底层使用 [config](https://crates.io/crates/config) crate，并以 `axum_cloud::config` 重新导出。加载配置后放入 `GlobalState.config`。

支持的格式由 feature 控制：
- `config-yaml`（默认）：YAML
- `config-json`：JSON
- `config-toml`：TOML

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

`Config::builder()` 支持多个 source（`config::File`、`config::Environment` 等）合并；类型校验可结合 `serde`、`validator` 等生态 crate。详见 [example](example/) 中的 `setting.yml` 与 `/config` 路由。

### auth
鉴权通过实现 `Checker` 完成。返回 `Ok(())` 放行，返回 `Err(Response)` 拒绝（响应会原样返回给客户端）：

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

每个路由是一个 `Router`，包含路径、axum `MethodRouter`、可选的 checker 以及（feature `csrf`）CSRF 校验级别：

```rust
ApiRouter {
    path: String::from("/admin"),
    route: get(admin_page),
    checker: Some(Arc::new(AuthChecker { need_admin: true })),
    csrf: CSRFType::Disabled,
}
```

用 `build_router` 生成 axum `Router` 并挂载到 `/api`：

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

- 空 `path` 的路由会被跳过
- 同一 path 的多个方法由 axum `MethodRouter` 原生合并；错误方法自动返回 405 + `Allow`
- 鉴权 checker 总是先于 CSRF 执行
- axum 会把 `HEAD` 路由到 `GET` handler，因此 `HEAD` 也会经过鉴权/CSRF
- 关闭 `csrf` feature 时 `build_router(routes)` 不需要传入 csrf 中间件

### request
提供请求级扩展数据。`request::Middleware`（Tower layer）把 `Arc<Extension>` 放入 request extensions：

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

handler 中可以直接提取：`axum::Extension<Arc<axum_cloud::request::Extension>>`。

```rust
let app = request::Middleware::new()
    .real_ip(|req| /* 从可信代理头解析真实 IP */)
    .lang(|req| /* 返回语言或 None */)
    .state(state.clone())   // feature `state`：语言回退/响应翻译 + router state
    .apply(router);
```

- `real_ip`：默认使用 axum `ConnectInfo<SocketAddr>` 的对端地址（需要用 `app.into_make_service_with_connect_info::<SocketAddr>()` 启动），缺失时回退 `0.0.0.0:0`。默认不信任 `X-Real-IP` / `X-Forwarded-For` 等转发头；只有在可信反向代理后面时才在回调中读取它们
- `lang`（feature `i18n`）：默认 `get_lang`，只解析 `Accept-Language`（按 `q` 权重取最优，`*`、全 `q=0` 或非法头返回 `None`）；`None` 时回退 `state.locale.default`（关联了 state 时）或 `"en-US"`
- `.state(state)`（feature `state`）：提供语言回退和响应自动翻译使用的 `GlobalState`
- `.apply(router)`（feature `state`）：等价于 `router.layer(self).with_state(state)`，一步完成挂载中间件与安装 router state；未调用 `.state(...)` 时会 panic

### response
提供统一的响应类型。启用 `i18n` 时 message 会自动翻译；启用 `response-json` 时 `JsonResponse` 会把 body 序列化为 JSON。

可以用响应码（见 `response-build`）或原始 HTTP 状态码构造响应：

```rust
use axum_cloud::{
    axum::http::StatusCode,
    response::JsonResponse,
};

JsonResponse::new(GeneralResponse::Ok)                              // 200 + 业务码/消息
JsonResponse::new(GeneralResponse::Ok).data(...)                    // 带数据
JsonResponse::new(GeneralResponse::Ok).builder(|b| { ... })         // 追加/修改响应头
JsonResponse::created(GeneralResponse::Ok, "/item/1")               // 201 + Location
JsonResponse::new_code(StatusCode::OK).message("hello")             // 原始状态码
JsonResponse::redirect(StatusCode::FOUND, "/login")                 // 3xx + Location
```

快捷方法：`Response::no_content()`（204）、`Response::bad_request(msg)`、`Response::forbidden()`、`Response::not_found()`；`Response::file(name, bytes)` 返回文件下载响应（`application/octet-stream` + `Content-Disposition: attachment`）。

启用 `response-json` 时：

```rust
let data = map! {
    "key1" => "value1",
    "key2" => "value2"
};
JsonResponse::new(GeneralResponse::Ok).json(data)
```

- 2xx 成功响应 body 为 `{"code": ..., "message": ..., "data": ...}`（`204` 无 body、无 JSON 头）
- 非 2xx 响应忽略 `code`/`data`，body 为纯文本 message（空 message 则为空 body、无 Content-Type）
- handler 可以返回 `RspResult<T>`；`ResponseError` 可以包装任意标准错误，返回 500，body 为错误 `Display` 输出的纯文本
- `builder` 回调里插入非法响应头（包括非法的 `Location`）会返回 500，body 为 `invalid response header` 纯文本，不会 panic；`Response::file` 非法文件名同理返回 500 纯文本 `invalid file name`
- message 自动翻译仅在 2xx 成功响应生效；也可以在 handler 中显式调用 `i18n_message_with(&locale, lang)`

### response-build
在 `build.rs` 中把 YAML 响应码生成为 Rust 枚举（feature `response-build`）：

1. 创建响应 YAML 文件，一个文件对应一个枚举（例如 `response/example.yml` → `ExampleResponse`），每项为 `name: {code, message}`，`message` 是 i18n key：

```yaml
Ok:
  code: 0
  message: "response.ok"
```

2. 在 `build.rs` 中生成源码（把 `response-build` 作为 build dependency）：

```rust
use axum_cloud::response_build::generate_response;

fn main() {
    println!("cargo:rerun-if-changed=response");
    generate_response("", "response", "response.rs").unwrap();
}
```

3. 用 `include!` 引入生成的文件（枚举自动实现 `ResponseCodeTrait`）：

```rust
include!(concat!(env!("OUT_DIR"), "/response.rs"));
```

详细用法见 [example](example/) 示例。

### traceid
feature `traceid`：`request::Middleware` 自动为每个请求分配 trace id 并透传，无需额外挂载 `tower-http` layer。

- 如果请求已带有 `tower_http::request_id::RequestId` extension（例如外层显式加了 `SetRequestIdLayer`），复用该值
- 否则生成新的 UUID，并覆盖客户端传入的 trace header（默认不信任客户端提供的 trace id）
- id 写入 `Extension.trace_id`，同时按配置的响应头名称写回响应（默认 `x-request-id`）；如果 handler 自己设置了该响应头则保留 handler 的值
- 可通过 `.trace_header(HeaderName)` 自定义头名称

```rust
let app = request::Middleware::new()
    .trace_header(axum_cloud::axum::http::HeaderName::from_static("x-trace-id"))
    .apply(router);
```

如果在可信代理后面需要沿用上游 trace id，可以在 `request::Middleware` 外层显式加 `tower_http::request_id::SetRequestIdLayer`（它会把请求头写入 `RequestId` extension，`request::Middleware` 会复用该 extension）。

### csrf
使用[双提交 cookie](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html#alternative-using-a-double-submit-cookie-pattern)模式防御 CSRF。

token 存在 cookie 中，并必须在 header（或查询参数，一般仅用于 WebSocket）中回显。框架只负责传输层的双提交校验：token 对用户是否真正有效（例如是否绑定会话）属于应用逻辑，应在 `checker` 回调中完成。CSRF 在鉴权之后检查。

重复或为空的 CSRF cookie、header、查询参数都会被拒绝；重复或非 UTF-8 的 header 不会回退到查询参数；token 使用常量时间比较。`Param` 模式的 token 会出现在 URL 中，可能通过 `Referer`、日志和浏览器历史泄漏，优先使用 `Header`；建议使用 `__Host-` cookie 前缀，并在认证后轮换 token。

通过 `Router.csrf` 为每个路由配置校验级别：
- `CSRFType::Header` / `CSRFType::Param`：检查所有[不安全](https://developer.mozilla.org/en-US/docs/Glossary/Safe/HTTP)方法；`Param` 额外接受查询参数中的 token
- `CSRFType::ForceHeader` / `CSRFType::ForceParam`：所有方法都检查，包括安全方法
- `CSRFType::Disabled`：该路由永不检查

通常 `Param` 和 `ForceParam` 只应用于 WebSocket。

```rust
let csrf = csrf::Middleware::new(
    String::from("CSRF_TOKEN"),     // csrf cookie
    String::from("X-CSRF-Token"),   // csrf header/param
    // checker 是应用校验 token 的地方（例如绑定到会话）
    |req, token| async move { Ok(true) },
);
```

双提交校验失败时返回 `400 Bad Request`（`CSRF check failed`）；checker 返回 `Ok(false)` 同样返回 400，返回 `Err(Response)` 则原样返回该响应。

### macros
feature `macros`（默认）提供 `#[axum_cloud::main]`，等价于 `#[axum_cloud::tokio::main(crate = "axum_cloud::tokio")]`。运行时取自重新导出的 `axum_cloud::tokio`，因此使用该宏的 crate 不需要直接依赖 `tokio`：

```rust
#[axum_cloud::main]
async fn main() {
    let server = app.bind("127.0.0.1:3000").await.unwrap();
    server.start().await.unwrap();
}
```

### utils
通用工具函数（feature `utils`）：

- `is_unique(iter)`：判断迭代器中的值是否互不重复
- `is_default(&t)`：判断值是否等于 `Default::default()`
- `rand_string(n)`：生成长度为 `n` 的随机字符串（`[a-zA-Z0-9]`）
- `rand_string_hex(n)`：生成 `n` 位随机十六进制字符串（`[a-f0-9]`），由 `rand` 生成字节后转 hex 并截断
- `rand_string_all(n)`：生成 `n` 位可打印 ASCII 随机字符串（`!` 到 `~`）
- `restart()`：用当前可执行文件和相同命令行参数启动新进程（继承环境变量、stdio 和工作目录），返回 `Child`；调用方随后应让当前进程退出

```rust
use axum_cloud::utils::{rand_string, rand_string_hex};

let token = rand_string(32);
let id = rand_string_hex(16);
```

### rustls
feature `rustls`（默认关闭，包含在 `all` 中）基于 [axum-server](https://crates.io/crates/axum-server) 提供 TLS 监听，并重新导出 `axum_cloud::axum_server`。使用 `App::bind_rustls`：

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

- `RustlsConfig` 支持 `from_pem` / `from_pem_file`、`from_der`、SNI 多证书（`from_sni_pem_files`）以及运行期热更新（`reload_from_pem_file` 等）
- `bind_rustls` 返回与 `bind` 相同的 `state::Server`：`local_addr()`、`ConnectInfo<SocketAddr>` 对端地址、`ServerHandle` 启动/停止状态与 `state.server.stop(...)` 优雅关闭行为一致
- 与 [security](#security) 的 HSTS 配合时按需启用 `set_default_hsts()`

## 开发

```bash
cargo clippy --workspace --all-features --all-targets -- -D clippy::all
cargo fmt --all -- --check
cargo test --workspace                 # 默认 feature
cargo test --workspace --all-features  # 包含 redis 测试（默认 ignored）
cargo test --workspace --all-features -- --ignored  # 需要 127.0.0.1:6379 上的 Redis
cargo doc --workspace --no-deps --all-features
```

## 许可证

本项目使用 MIT 许可证。
