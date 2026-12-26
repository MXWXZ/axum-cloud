//! Session management built on [tower-sessions] with [`MemoryDB`] storage.
//!
//! [`layer`] returns a configured [`tower_sessions::SessionManagerLayer`] backed by
//! [`MemorySessionStore`], so `DefaultBackend` and Redis share the same session
//! storage as the rest of the framework. Handlers extract [`Session`] directly.
//!
//! With the `state` feature, `request::Middleware::apply` installs this layer
//! automatically using `state.memorydb` (customize it with
//! `Middleware::session_config`, e.g. `.with_secure(false)` for local HTTP);
//! `layer` remains available for standalone `.layer(...)` usage.
//!
//! # Example
//!
//! ```rust
//! use std::sync::Arc;
//!
//! use axum_cloud::{
//!     axum::{Router, routing::get},
//!     memorydb::default::DefaultBackend,
//!     session::{self, Session},
//! };
//!
//! async fn handler(session: Session) -> &'static str {
//!     let visited = session.get::<u32>("visited").await.unwrap().unwrap_or(0);
//!     session.insert("visited", visited + 1).await.unwrap();
//!     "ok"
//! }
//!
//! let _app: Router = Router::new()
//!     .route("/", get(handler))
//!     .layer(session::layer(Arc::new(DefaultBackend::new())));
//! ```
//!
//! # Per-session TTL
//!
//! Use tower-sessions' native expiry API instead of a reserved session field:
//!
//! ```rust
//! use axum_cloud::session::{Duration, Session, SessionExt};
//!
//! async fn handler(session: Session) {
//!     session.set_ttl(Duration::milliseconds(30_000));
//!     session.insert("user", "alice").await.unwrap();
//! }
//! ```
//!
//! `set_ttl` overrides both the storage TTL and the cookie `Max-Age` for this session
//! when it is saved. The override is applied on each save, so call it whenever the
//! session is modified (or configure a global sliding expiry on the layer with
//! `SessionManagerLayer::with_expiry`).
use std::{fmt, sync::Arc, time::Duration as StdDuration};

use async_trait::async_trait;
use tower_sessions::{
    SessionStore,
    cookie::time::OffsetDateTime,
    session::{Id, Record},
    session_store::{self, Error as StoreError},
};

use crate::memorydb::MemoryDB;

pub use tower_sessions;
pub use tower_sessions::cookie::SameSite;
pub use tower_sessions::cookie::time::Duration;
pub use tower_sessions::{Expiry, Session, SessionManagerLayer};

/// Default prefix for session record keys in [`MemoryDB`].
const DEFAULT_KEY_PREFIX: &str = "session:";

/// Session store backed by [`MemoryDB`].
///
/// Each session is stored as a JSON-serialized tower-sessions record under
/// `{key_prefix}{session_id}` with a TTL derived from the session's expiry date.
#[derive(Clone)]
pub struct MemorySessionStore {
    client: Arc<dyn MemoryDB>,
    key_prefix: Arc<str>,
}

impl fmt::Debug for MemorySessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemorySessionStore")
            .field("key_prefix", &self.key_prefix)
            .finish_non_exhaustive()
    }
}

fn backend_error(err: crate::memorydb::MemoryDBError) -> StoreError {
    StoreError::Backend(err.to_string())
}

impl MemorySessionStore {
    /// Create a session store using `client` as the backing [`MemoryDB`].
    pub fn new(client: Arc<dyn MemoryDB>) -> Self {
        Self {
            client,
            key_prefix: Arc::from(DEFAULT_KEY_PREFIX),
        }
    }

    /// Set the key prefix used in [`MemoryDB`] (default `session:`).
    pub fn with_key_prefix(mut self, prefix: impl Into<Arc<str>>) -> Self {
        self.key_prefix = prefix.into();
        self
    }

    fn key(&self, id: &Id) -> String {
        format!("{}{id}", self.key_prefix)
    }

    fn remaining(expiry_date: OffsetDateTime) -> StdDuration {
        let millis = (expiry_date - OffsetDateTime::now_utc()).whole_milliseconds();
        if millis <= 0 {
            StdDuration::ZERO
        } else {
            StdDuration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
        }
    }

    async fn write(&self, record: &Record) -> session_store::Result<()> {
        let body =
            serde_json::to_string(record).map_err(|err| StoreError::Encode(err.to_string()))?;
        self.client
            .set_ex(
                &self.key(&record.id),
                &body,
                &Self::remaining(record.expiry_date),
            )
            .await
            .map_err(backend_error)
    }
}

#[async_trait]
impl SessionStore for MemorySessionStore {
    async fn create(&self, record: &mut Record) -> session_store::Result<()> {
        // Collision mitigation: regenerate the id while an active session exists.
        loop {
            let existing = self
                .client
                .get(&self.key(&record.id))
                .await
                .map_err(backend_error)?;
            if existing.is_none() {
                break;
            }
            record.id = Id::default();
        }
        self.write(record).await
    }

    async fn save(&self, record: &Record) -> session_store::Result<()> {
        self.write(record).await
    }

    async fn load(&self, session_id: &Id) -> session_store::Result<Option<Record>> {
        let Some(body) = self
            .client
            .get(&self.key(session_id))
            .await
            .map_err(backend_error)?
        else {
            return Ok(None);
        };
        // Corrupt state is treated as data loss (an empty session) instead of an
        // error that would fail the request.
        let Ok(record) = serde_json::from_str::<Record>(&body) else {
            return Ok(None);
        };
        if record.expiry_date <= OffsetDateTime::now_utc() {
            return Ok(None);
        }
        Ok(Some(record))
    }

    async fn delete(&self, session_id: &Id) -> session_store::Result<()> {
        self.client
            .del(&self.key(session_id))
            .await
            .map_err(backend_error)?;
        Ok(())
    }
}

/// Create the session middleware layer using `client` as the session store.
///
/// Returns a [`SessionManagerLayer`] backed by [`MemorySessionStore`] with defaults:
/// cookie name `id`, `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, plaintext
/// session id cookie (no cookie encryption). Chain [`SessionManagerLayer`] methods
/// to customize, e.g. `.with_secure(false)` for local HTTP or
/// `.with_expiry(Expiry::OnInactivity(Duration::days(7)))`.
pub fn layer(client: Arc<dyn MemoryDB>) -> SessionManagerLayer<MemorySessionStore> {
    SessionManagerLayer::new(MemorySessionStore::new(client))
        .with_name("id")
        .with_http_only(true)
        .with_same_site(SameSite::Lax)
        .with_secure(true)
        .with_path("/")
}

/// Convenience helpers for [`Session`].
pub trait SessionExt {
    /// Override this session's time-to-live.
    ///
    /// Equivalent to
    /// `session.set_expiry(Some(Expiry::OnInactivity(ttl)))`: the storage TTL and the
    /// cookie `Max-Age` both use `ttl` the next time the session is saved.
    fn set_ttl(&self, ttl: Duration);
}

impl SessionExt for Session {
    fn set_ttl(&self, ttl: Duration) {
        self.set_expiry(Some(Expiry::OnInactivity(ttl)));
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request as HttpRequest, StatusCode, header},
        response::Response,
        routing::get,
    };
    use tower::ServiceExt;

    use super::*;
    use crate::memorydb::{MemoryDB, default::DefaultBackend};

    fn backend() -> Arc<dyn MemoryDB> {
        Arc::new(DefaultBackend::new())
    }

    fn request() -> HttpRequest<Body> {
        HttpRequest::builder().uri("/").body(Body::empty()).unwrap()
    }

    async fn call(app: &Router, req: HttpRequest<Body>) -> Response {
        app.clone().oneshot(req).await.unwrap()
    }

    fn find_cookie(rsp: &Response) -> Option<tower_sessions::cookie::Cookie<'static>> {
        rsp.headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| tower_sessions::cookie::Cookie::parse(v.to_owned()).ok())
            .find(|c| c.name() == "id")
    }

    async fn insert_count(session: Session) -> StatusCode {
        session.insert("count", 1).await.unwrap();
        StatusCode::OK
    }

    async fn read_count(session: Session) -> String {
        session
            .get::<i32>("count")
            .await
            .unwrap()
            .map_or_else(|| "none".to_owned(), |v| v.to_string())
    }

    async fn bump_count(session: Session) -> StatusCode {
        let count = session.get::<i32>("count").await.unwrap().unwrap_or(0);
        session.insert("count", count + 1).await.unwrap();
        StatusCode::OK
    }

    async fn flush_session(session: Session) -> StatusCode {
        session.flush().await.unwrap();
        StatusCode::OK
    }

    async fn cycle_session(session: Session) -> StatusCode {
        session.cycle_id().await.unwrap();
        StatusCode::OK
    }

    #[tokio::test]
    async fn new_session_is_saved_with_a_secure_cookie() {
        let backend = backend();
        let app = Router::new()
            .route("/", get(insert_count))
            .layer(layer(backend.clone()));

        let rsp = call(&app, request()).await;
        assert_eq!(rsp.status(), StatusCode::OK);
        let cookie = find_cookie(&rsp).expect("session cookie");
        assert_eq!(cookie.name(), "id");
        assert!(!cookie.value().is_empty());
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(cookie.secure(), Some(true));
        assert_eq!(cookie.same_site(), Some(SameSite::Lax));
        assert_eq!(cookie.path(), Some("/"));

        let keys = backend.keys("session:*").await.unwrap();
        assert_eq!(keys.len(), 1);
        let ttl = backend.ttl(&keys[0]).await.unwrap().unwrap();
        assert!(ttl > StdDuration::from_secs(13 * 24 * 60 * 60));
        assert!(ttl <= StdDuration::from_secs(14 * 24 * 60 * 60));
    }

    #[tokio::test]
    async fn subsequent_requests_load_the_session() {
        let backend = backend();
        let app = Router::new()
            .route("/insert", get(insert_count))
            .route("/read", get(read_count))
            .route("/bump", get(bump_count))
            .layer(layer(backend.clone()));

        let rsp = call(
            &app,
            HttpRequest::builder()
                .uri("/insert")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let cookie = find_cookie(&rsp).unwrap();

        // An unchanged session is not written back and gets no new cookie.
        let req = HttpRequest::builder()
            .uri("/read")
            .header(header::COOKIE, format!("id={}", cookie.value()))
            .body(Body::empty())
            .unwrap();
        let rsp = call(&app, req).await;
        assert!(find_cookie(&rsp).is_none());
        let body = to_bytes(rsp.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], b"1");
        assert_eq!(backend.keys("session:*").await.unwrap().len(), 1);

        // A modified session is persisted and receives a fresh cookie.
        let req = HttpRequest::builder()
            .uri("/bump")
            .header(header::COOKIE, format!("id={}", cookie.value()))
            .body(Body::empty())
            .unwrap();
        let rsp = call(&app, req).await;
        assert!(find_cookie(&rsp).is_some());
        let req = HttpRequest::builder()
            .uri("/read")
            .header(header::COOKIE, format!("id={}", cookie.value()))
            .body(Body::empty())
            .unwrap();
        let rsp = call(&app, req).await;
        let body = to_bytes(rsp.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], b"2");
    }

    #[tokio::test]
    async fn flush_deletes_state_and_removes_cookie() {
        let backend = backend();
        let app = Router::new()
            .route("/insert", get(insert_count))
            .route("/flush", get(flush_session))
            .layer(layer(backend.clone()));

        let rsp = call(
            &app,
            HttpRequest::builder()
                .uri("/insert")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let cookie = find_cookie(&rsp).unwrap();

        let req = HttpRequest::builder()
            .uri("/flush")
            .header(header::COOKIE, format!("id={}", cookie.value()))
            .body(Body::empty())
            .unwrap();
        let rsp = call(&app, req).await;
        assert_eq!(rsp.status(), StatusCode::OK);
        let removal = find_cookie(&rsp).expect("removal cookie");
        assert!(removal.value().is_empty());
        assert!(backend.keys("session:*").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn cycle_id_rotates_key_and_keeps_state() {
        let backend = backend();
        let app = Router::new()
            .route("/insert", get(insert_count))
            .route("/cycle", get(cycle_session))
            .route("/read", get(read_count))
            .layer(layer(backend.clone()));

        let rsp = call(
            &app,
            HttpRequest::builder()
                .uri("/insert")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let old = find_cookie(&rsp).unwrap();

        let req = HttpRequest::builder()
            .uri("/cycle")
            .header(header::COOKIE, format!("id={}", old.value()))
            .body(Body::empty())
            .unwrap();
        let rsp = call(&app, req).await;
        let new = find_cookie(&rsp).expect("new cookie");
        assert_ne!(old.value(), new.value());
        assert_eq!(backend.keys("session:*").await.unwrap().len(), 1);

        let req = HttpRequest::builder()
            .uri("/read")
            .header(header::COOKIE, format!("id={}", new.value()))
            .body(Body::empty())
            .unwrap();
        let rsp = call(&app, req).await;
        let body = to_bytes(rsp.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], b"1");
    }

    #[tokio::test]
    async fn per_session_ttl_controls_cookie_and_store_ttl() {
        async fn set_ttl_handler(session: Session) -> StatusCode {
            session.set_ttl(Duration::seconds(5));
            session.insert("count", 1).await.unwrap();
            StatusCode::OK
        }

        let backend = backend();
        let app = Router::new()
            .route("/", get(set_ttl_handler))
            .layer(layer(backend.clone()));

        let rsp = call(&app, request()).await;
        assert_eq!(rsp.status(), StatusCode::OK);
        let cookie = find_cookie(&rsp).expect("session cookie");
        assert_eq!(cookie.max_age(), Some(Duration::seconds(5)));

        let keys = backend.keys("session:*").await.unwrap();
        assert_eq!(keys.len(), 1);
        let ttl = backend.ttl(&keys[0]).await.unwrap().unwrap();
        assert!(ttl > StdDuration::from_secs(4));
        assert!(ttl <= StdDuration::from_secs(5));
    }

    // Silence the unused-helper warning when only a subset of tests is compiled.
    #[tokio::test]
    async fn store_roundtrip_collision_and_corrupt_state() {
        let backend = backend();
        let store = MemorySessionStore::new(backend.clone());
        let expiry = OffsetDateTime::now_utc() + Duration::seconds(60);
        let mut record = Record {
            id: Id::default(),
            data: Default::default(),
            expiry_date: expiry,
        };

        store.create(&mut record).await.unwrap();
        let loaded = store.load(&record.id).await.unwrap().unwrap();
        assert_eq!(loaded.id, record.id);

        // Collision mitigation: an existing id is reassigned.
        let original_id = record.id;
        let mut duplicate = Record {
            id: original_id,
            data: Default::default(),
            expiry_date: expiry,
        };
        store.create(&mut duplicate).await.unwrap();
        assert_ne!(duplicate.id, original_id);
        assert!(store.load(&duplicate.id).await.unwrap().is_some());

        store.delete(&record.id).await.unwrap();
        assert!(store.load(&record.id).await.unwrap().is_none());

        // Corrupt stored state is treated as data loss.
        backend
            .set(&store.key(&duplicate.id), "not json")
            .await
            .unwrap();
        assert!(store.load(&duplicate.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn expired_record_is_not_returned() {
        let backend = backend();
        let store = MemorySessionStore::new(backend);
        let mut record = Record {
            id: Id::default(),
            data: Default::default(),
            expiry_date: OffsetDateTime::now_utc() - Duration::seconds(1),
        };
        store.create(&mut record).await.unwrap();
        assert!(store.load(&record.id).await.unwrap().is_none());
    }
}
