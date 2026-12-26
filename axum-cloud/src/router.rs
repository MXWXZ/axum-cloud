//! Declarative router with per-route auth and CSRF configuration.
//!
//! Build a `Vec<Router>` and pass it to [`build_router`]; the returned
//! [`axum::Router`] can be nested (`Router::nest("/api", build_router(...))`) or used
//! directly. Each route runs the [`Checker`] auth guard first, then CSRF (feature
//! `csrf`).
use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use async_trait::async_trait;
use axum::{Router as AxumRouter, extract::Request, response::Response, routing::MethodRouter};
use tower::{Layer, Service};

/// Per-route permission checker.
///
/// Return `Ok(())` to allow the request, or an `Err(Response)` (e.g.
/// `StatusCode::UNAUTHORIZED.into_response()` / `StatusCode::FORBIDDEN.into_response()`)
/// to reject it.
#[async_trait]
pub trait Checker: Send + Sync {
    async fn check(&self, req: &mut Request) -> Result<(), Response>;
}

#[cfg(feature = "csrf")]
/// Per-route CSRF enforcement level (see [`crate::csrf`]).
///
/// By default checks apply to all unsafe methods; `ForceHeader`/`ForceParam` check on
/// every method, and `Disabled` never checks.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CSRFType {
    /// Check the token in the configured header on unsafe methods only.
    Header,
    /// Like [`CSRFType::Header`], but also accepts the token as a query parameter
    /// (generally only for websocket).
    Param,
    /// Like [`CSRFType::Header`], but safe methods are checked too.
    ForceHeader,
    /// Like [`CSRFType::Param`], but safe methods are checked too.
    ForceParam,
    /// Never check CSRF for this route.
    Disabled,
}

#[cfg(feature = "csrf")]
impl CSRFType {
    /// Whether CSRF checks are disabled for the route.
    pub fn is_disabled(self) -> bool {
        matches!(self, Self::Disabled)
    }

    /// Whether the token may also be supplied as a query parameter.
    pub fn is_param(self) -> bool {
        matches!(self, Self::Param | Self::ForceParam)
    }

    /// Whether safe methods are checked too.
    pub fn is_force(self) -> bool {
        matches!(self, Self::ForceHeader | Self::ForceParam)
    }
}

/// A route entry for [`build_router`].
pub struct Router<S = ()> {
    /// Route path registered on the router.
    pub path: String,
    /// Axum method router (method + handler).
    pub route: MethodRouter<S>,
    /// Auth checker; `None` skips the auth check for this route.
    pub checker: Option<Arc<dyn Checker>>,
    #[cfg(feature = "csrf")]
    /// CSRF enforcement level for this route.
    pub csrf: CSRFType,
}

#[derive(Clone)]
struct RouteGuard {
    checker: Option<Arc<dyn Checker>>,
    #[cfg(feature = "csrf")]
    csrf: CSRFType,
    #[cfg(feature = "csrf")]
    csrf_mw: crate::csrf::Middleware,
}

impl<S> Layer<S> for RouteGuard {
    type Service = RouteGuardService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RouteGuardService {
            inner,
            guard: self.clone(),
        }
    }
}

#[derive(Clone)]
struct RouteGuardService<S> {
    inner: S,
    guard: RouteGuard,
}

impl<S> Service<Request> for RouteGuardService<S>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        let guard = self.guard.clone();
        let mut inner = self.inner.clone();
        Box::pin(async move {
            if let Some(checker) = &guard.checker
                && let Err(response) = checker.check(&mut req).await
            {
                return Ok(response);
            }
            #[cfg(feature = "csrf")]
            if let Err(response) = guard.csrf_mw.check(&req, guard.csrf).await {
                return Ok(response);
            }
            inner.call(req).await
        })
    }
}

/// Build an [`axum::Router`] from `router`, wrapping each route with the auth guard
/// and, with feature `csrf`, the CSRF middleware (auth runs first, then CSRF).
///
/// Routes with an empty `path` are skipped. Each `route` must have at least one method
/// handler (an empty [`MethodRouter`] cannot be guarded).
pub fn build_router<S>(
    router: Vec<Router<S>>,
    #[cfg(feature = "csrf")] csrf: crate::csrf::Middleware,
) -> AxumRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    let mut app = AxumRouter::<S>::new();
    for i in router.into_iter().filter(|i| !i.path.is_empty()) {
        let guard = RouteGuard {
            checker: i.checker,
            #[cfg(feature = "csrf")]
            csrf: i.csrf,
            #[cfg(feature = "csrf")]
            csrf_mw: csrf.clone(),
        };
        app = app.route(&i.path, i.route.route_layer(guard));
    }
    app
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use axum::{
        Router as AxumRouter,
        body::Body,
        http::{Method, Request as HttpRequest, StatusCode, header},
        response::IntoResponse,
        routing::{get, post},
    };
    use tower::ServiceExt;

    use super::*;

    fn router(path: &str, route: MethodRouter) -> Router {
        Router {
            path: path.to_owned(),
            route,
            checker: None,
            #[cfg(feature = "csrf")]
            csrf: CSRFType::Disabled,
        }
    }

    fn request(method: Method, uri: &str) -> HttpRequest<Body> {
        HttpRequest::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    async fn call(routers: Vec<Router>, req: HttpRequest<Body>) -> Response {
        #[cfg(not(feature = "csrf"))]
        let app = AxumRouter::new().nest("/api", build_router(routers));
        #[cfg(feature = "csrf")]
        let app = AxumRouter::new().nest(
            "/api",
            build_router(
                routers,
                crate::csrf::Middleware::new(
                    "_csrf".to_owned(),
                    "x-csrf".to_owned(),
                    |_, _| async { Ok::<_, Response>(true) },
                ),
            ),
        );
        app.oneshot(req).await.unwrap()
    }

    fn get_and_post() -> Vec<Router> {
        vec![
            router("/hello", get(|| async { StatusCode::OK })),
            router("/hello", post(|| async { StatusCode::CREATED })),
        ]
    }

    struct Reject;

    #[async_trait]
    impl Checker for Reject {
        async fn check(&self, _req: &mut Request) -> Result<(), Response> {
            Err(StatusCode::UNAUTHORIZED.into_response())
        }
    }

    #[tokio::test]
    async fn checker_can_reject_request() {
        let routers = vec![Router {
            path: "/hello".to_owned(),
            route: get(|| async { StatusCode::OK }),
            checker: Some(Arc::new(Reject)),
            #[cfg(feature = "csrf")]
            csrf: CSRFType::Disabled,
        }];
        let resp = call(routers, request(Method::GET, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn wrong_method_returns_405() {
        let routers = vec![router("/hello", post(|| async { StatusCode::OK }))];
        let resp = call(routers, request(Method::GET, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            resp.headers()
                .get(header::ALLOW)
                .and_then(|v| v.to_str().ok()),
            Some("POST")
        );
    }

    struct Allow(Arc<AtomicBool>);

    #[async_trait]
    impl Checker for Allow {
        async fn check(&self, _req: &mut Request) -> Result<(), Response> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn checker_can_allow_request() {
        let called = Arc::new(AtomicBool::new(false));
        let routers = vec![Router {
            path: "/hello".to_owned(),
            route: get(|| async { StatusCode::OK }),
            checker: Some(Arc::new(Allow(called.clone()))),
            #[cfg(feature = "csrf")]
            csrf: CSRFType::Disabled,
        }];

        let resp = call(routers, request(Method::GET, "/api/hello")).await;

        assert_eq!(resp.status(), StatusCode::OK);
        assert!(called.load(Ordering::SeqCst));
    }

    #[cfg(feature = "csrf")]
    #[tokio::test]
    async fn auth_checker_runs_before_csrf() {
        let csrf_ran = Arc::new(AtomicBool::new(false));
        let csrf_ran_clone = csrf_ran.clone();
        let routers = vec![Router {
            path: "/hello".to_owned(),
            route: post(|| async { StatusCode::OK }),
            checker: Some(Arc::new(Reject)),
            csrf: CSRFType::Header,
        }];
        let csrf =
            crate::csrf::Middleware::new("_csrf".to_owned(), "x-csrf".to_owned(), move |_, _| {
                csrf_ran_clone.store(true, Ordering::SeqCst);
                async { Ok::<_, Response>(true) }
            });
        let app = AxumRouter::new().nest("/api", build_router(routers, csrf));

        let resp = app
            .oneshot(request(Method::POST, "/api/hello"))
            .await
            .unwrap();

        // The auth checker rejects before the CSRF middleware is reached.
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(!csrf_ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn empty_path_routes_are_ignored() {
        let ignored = router("", get(|| async { StatusCode::OK }));
        let valid = router("/hello", get(|| async { StatusCode::OK }));

        // Registering an empty path must not panic; the valid route still works.
        let resp = call(vec![ignored, valid], request(Method::GET, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = call(
            vec![router("", get(|| async { StatusCode::OK }))],
            request(Method::GET, "/api/hello"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    fn rejected_routes() -> Vec<Router> {
        vec![
            Router {
                path: "/hello".to_owned(),
                route: get(|| async { StatusCode::OK }),
                checker: Some(Arc::new(Reject)),
                #[cfg(feature = "csrf")]
                csrf: CSRFType::Disabled,
            },
            Router {
                path: "/hello".to_owned(),
                route: post(|| async { StatusCode::OK }),
                checker: Some(Arc::new(Reject)),
                #[cfg(feature = "csrf")]
                csrf: CSRFType::Disabled,
            },
        ]
    }

    #[tokio::test]
    async fn checker_runs_for_every_method_on_the_same_path() {
        for req in [
            request(Method::GET, "/api/hello"),
            request(Method::POST, "/api/hello"),
        ] {
            assert_eq!(
                call(rejected_routes(), req).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }

    #[tokio::test]
    async fn head_requests_are_routed_to_get_and_guarded() {
        // Axum routes HEAD to the GET handler, so the guard runs for HEAD too.
        let resp = call(rejected_routes(), request(Method::HEAD, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[cfg(feature = "csrf")]
    #[tokio::test]
    async fn disabled_csrf_does_not_disable_auth() {
        let routers = vec![Router {
            path: "/hello".to_owned(),
            route: post(|| async { StatusCode::OK }),
            checker: Some(Arc::new(Reject)),
            csrf: CSRFType::Disabled,
        }];

        // No CSRF token at all: the auth checker still rejects the request.
        let resp = call(routers, request(Method::POST, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn all_methods_on_same_path_are_registered() {
        let resp = call(get_and_post(), request(Method::GET, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = call(get_and_post(), request(Method::POST, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        let resp = call(get_and_post(), request(Method::PUT, "/api/hello")).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        let allow = resp
            .headers()
            .get(header::ALLOW)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        // Axum's Allow header lists GET/HEAD for the GET route and POST.
        assert!(allow.contains("GET"), "{allow}");
        assert!(allow.contains("HEAD"), "{allow}");
        assert!(allow.contains("POST"), "{allow}");
    }
}
