use std::{collections::HashMap, sync::Arc};

use serde::{Deserialize, Serialize};
use tower_http::compression::CompressionLayer;

use axum_cloud::{
    async_trait,
    axum::{
        Router,
        extract::{Extension, Query, Request, State},
        http::{HeaderValue, StatusCode, header},
        response::{IntoResponse, Response},
        routing::get,
    },
    config::{Config, File},
    csrf,
    i18n::{Locale, i18n},
    logger::LoggerBuilder,
    map,
    memorydb::default::DefaultBackend,
    request,
    response::JsonResponse,
    router::{self, CSRFType, Checker, Router as ApiRouter},
    security::SecurityHeader,
    session::Session,
    state::{GlobalState, ServerHandle},
    t,
    tracing::{Level, debug, error, info, trace, warn},
};

include!(concat!(env!("OUT_DIR"), "/response.rs"));

async fn index() -> &'static str {
    "GET / - List available APIs\n\
     GET /api/admin?is_admin=1 - Admin page (auth requires is_admin=1)\n\
     GET /api/guest - Guest page\n\
     GET /api/csrf - Get the CSRF token cookie\n\
     POST /api/csrf - CSRF-protected endpoint (double submit cookie)\n\
     GET /config - Show loaded configuration\n\
     GET /i18n - Translate demo texts\n\
     GET /logger - Log messages at various levels\n\
     GET /memorydb - Use the shared memorydb\n\
     GET /request - Show request extension data\n\
     GET /response - Return a JSON response with auto-translated message\n\
     GET /session - Session counter demo\n\
     GET /shutdown - Shutdown the server gracefully"
}

async fn response() -> JsonResponse {
    JsonResponse::new(ExampleResponse::Ok).json(map! {"key1" => "value1"})
}

#[derive(Debug, Deserialize, Serialize)]
struct Setting {
    debug: Option<bool>,
    sub: SubSetting,
}

#[derive(Debug, Deserialize, Serialize)]
struct SubSetting {
    priority: u32,
    key: String,
}

async fn config_demo(State(state): State<Arc<GlobalState>>) -> JsonResponse {
    let setting: Setting = state.config.clone().try_deserialize().unwrap();
    JsonResponse::new(ExampleResponse::Ok).json(setting)
}

async fn i18n_demo(State(state): State<Arc<GlobalState>>) -> String {
    let en = t!(state.locale, "messages.greet", name = "Axum Cloud");
    let zh = t!(state.locale, "messages.greet", "zh-CN", name = "Axum Cloud");
    format!("en-US: {en}\nzh-CN: {zh}")
}

async fn logger() -> &'static str {
    trace!("trace message");
    debug!("debug message");
    info!(answer = 42, "info message");
    warn!("warn message");
    error!("error message");
    "logged trace/debug/info/warn/error messages"
}

async fn memorydb(State(state): State<Arc<GlobalState>>) -> String {
    let count = state.memorydb.incr("example:counter").await.unwrap();
    format!("counter={count}")
}

async fn session_demo(session: Session) -> String {
    let count = session.get::<u32>("count").await.unwrap().unwrap_or(0) + 1;
    session.insert("count", count).await.unwrap();
    format!("session count={count}")
}

const CSRF_COOKIE: &str = "csrf_token";
const CSRF_HEADER: &str = "x-csrf-token";
const CSRF_TOKEN: &str = "example-csrf-token";

struct AuthChecker {
    need_admin: bool,
}

#[async_trait]
impl Checker for AuthChecker {
    async fn check(&self, req: &mut Request) -> Result<(), Response> {
        // Admin is identified by `?is_admin=1` (or `is_admin=true`).
        let is_admin = Query::<HashMap<String, String>>::try_from_uri(req.uri())
            .ok()
            .is_some_and(|Query(query)| {
                matches!(
                    query.get("is_admin").map(String::as_str),
                    Some("1" | "true")
                )
            });
        if self.need_admin && !is_admin {
            Err((StatusCode::FORBIDDEN, "permission denied").into_response())
        } else {
            Ok(())
        }
    }
}

async fn guest_page() -> &'static str {
    "guest page"
}

async fn admin_page() -> &'static str {
    "admin page"
}

async fn csrf_token_page() -> Response {
    let mut response = format!(
        "csrf token: {CSRF_TOKEN}\n\
         cookie: {CSRF_COOKIE}={CSRF_TOKEN} (Path=/; SameSite=Strict)\n\
         send POST /api/csrf with the cookie and header {CSRF_HEADER}: {CSRF_TOKEN}"
    )
    .into_response();
    let cookie = format!("{CSRF_COOKIE}={CSRF_TOKEN}; Path=/; SameSite=Strict");
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("valid CSRF cookie header"),
    );
    response
}

async fn csrf_submit() -> &'static str {
    "csrf verified: double submit cookie matched"
}

async fn request_info(Extension(ext): Extension<Arc<request::Extension>>) -> String {
    format!(
        "start_time={}\nlang={}\ntrace_id={}\nreal_ip={}",
        ext.start_time, ext.lang, ext.trace_id, ext.real_ip
    )
}

async fn shutdown(State(state): State<Arc<GlobalState>>) -> String {
    let status = |state: &GlobalState| {
        format!(
            "running={} start_time={} stop_time={:?}",
            *state.server.running.read(),
            *state.server.start_time.read(),
            *state.server.stop_time.read(),
        )
    };

    let before = status(&state);
    state.server.stop(true);
    let after = status(&state);

    format!("shutting down\nbefore: {before}\nafter: {after}")
}

#[axum_cloud::main]
async fn main() {
    let _guard = LoggerBuilder::new().level(Level::TRACE).start();

    let config = Config::builder()
        .add_source(File::with_name(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/setting.yml"
        )))
        .build()
        .unwrap();

    let state = GlobalState {
        memorydb: Arc::new(DefaultBackend::new()),
        locale: Locale::new("en-US").add_locale(i18n!("locales")),
        config,
        server: ServerHandle::default(),
    }
    .build();

    let csrf_middleware = csrf::Middleware::new(
        CSRF_COOKIE.to_owned(),
        CSRF_HEADER.to_owned(),
        |_, token| async move {
            // Extra application-level validation (e.g. binding to a session) goes here.
            Ok::<_, Response>(token == CSRF_TOKEN)
        },
    );

    let api = router::build_router(
        vec![
            ApiRouter {
                path: "/guest".to_owned(),
                route: get(guest_page),
                checker: Some(Arc::new(AuthChecker { need_admin: false })),
                csrf: CSRFType::Disabled,
            },
            ApiRouter {
                path: "/admin".to_owned(),
                route: get(admin_page),
                checker: Some(Arc::new(AuthChecker { need_admin: true })),
                csrf: CSRFType::Disabled,
            },
            ApiRouter {
                path: "/csrf".to_owned(),
                route: get(csrf_token_page).post(csrf_submit),
                checker: None,
                csrf: CSRFType::Header,
            },
        ],
        csrf_middleware,
    );

    let router = Router::new()
        .route("/", get(index))
        .route("/config", get(config_demo))
        .route("/i18n", get(i18n_demo))
        .route("/logger", get(logger))
        .route("/memorydb", get(memorydb))
        .route("/request", get(request_info))
        .route("/response", get(response))
        .route("/session", get(session_demo))
        .route("/shutdown", get(shutdown))
        .nest("/api", api);
    let app = request::Middleware::new()
        .state(state)
        // `Secure` off so the demo works over local HTTP; keep the default `true` in production.
        .session_config(|layer| layer.with_secure(false))
        .apply(router)
        .layer(SecurityHeader::default().build())
        .layer(CompressionLayer::new())
        .with_ctrl_c(true);

    let server = app.bind("127.0.0.1:3000").await.unwrap();
    info!("listening on http://{}", server.local_addr().unwrap());
    server.start().await.unwrap();

    // HTTPS: comment out the HTTP block above and uncomment the block below.
    // let config = axum_cloud::axum_server::tls_rustls::RustlsConfig::from_pem_file(
    //     concat!(env!("CARGO_MANIFEST_DIR"), "/certs/cert.pem"),
    //     concat!(env!("CARGO_MANIFEST_DIR"), "/certs/key.pem"),
    // )
    // .await
    // .unwrap();
    // let server = app.bind_rustls("127.0.0.1:3000", config).await.unwrap();
    // info!("listening on https://{}", server.local_addr().unwrap());
    // server.start().await.unwrap();
}
