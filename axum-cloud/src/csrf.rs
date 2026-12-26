//! CSRF protection based on the [double submit cookie] pattern.
//!
//! The token is stored in a cookie and must be echoed in a header (or a query
//! parameter, generally only for websocket). Checks are applied per route through
//! [`crate::router::build_router`], and run **after** the auth checker.
//!
//! This middleware performs the transport-level double-submit check only. Whether a
//! matching token is actually valid for the user (for example, bound to the session)
//! is application-specific: implement that in the `checker` callback. Duplicated or
//! empty cookies, headers and query parameters are rejected, and tokens are compared
//! in constant time.
//!
//! `Param`/`ForceParam` put the token in the URL, where it can leak through
//! `Referer`, logs and browser history; prefer `Header` except for WebSocket
//! handshakes. A `__Host-` cookie prefix is recommended, and tokens should be rotated
//! after authentication or privilege changes.
//!
//! [double submit cookie]: https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html#alternative-using-a-double-submit-cookie-pattern
use std::{borrow::Cow, future::Future, pin::Pin, sync::Arc};

use axum::{
    body::Body,
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use subtle::ConstantTimeEq as _;

use crate::router::CSRFType;

/// Outcome of reading the CSRF header.
enum HeaderToken<'a> {
    /// The header is absent.
    Missing,
    /// The header is present exactly once with an empty value; a query parameter
    /// may still be used in `Param`/`ForceParam` mode.
    Empty,
    /// The header is present more than once or is not valid UTF-8.
    Invalid,
    /// The header is present exactly once with a non-empty value.
    Value(&'a str),
}

type CheckerFuture = Pin<Box<dyn Future<Output = Result<bool, Response>> + Send>>;
type CheckerFn = dyn Fn(Request, String) -> CheckerFuture + Send + Sync;

/// CSRF middleware, configured through [`crate::router::build_router`].
///
/// `cookie` is the cookie holding the token, `header` is the header (or query
/// parameter) expected to carry the same token, and `checker` is an extra validation
/// callback invoked with the request and the token after both values match. Returning
/// `Ok(false)` rejects the request with 400; returning `Err(response)` sends that
/// response as-is.
#[derive(Clone)]
pub struct Middleware {
    cookie: Arc<str>,
    header: Arc<str>,
    checker: Arc<CheckerFn>,
}

impl Middleware {
    /// Create a CSRF middleware checking `cookie` against `header` (or query
    /// parameter) and then running `checker(request, token)`.
    pub fn new<F, Fut>(cookie: String, header: String, checker: F) -> Self
    where
        F: Fn(Request, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool, Response>> + Send + 'static,
    {
        Self {
            cookie: Arc::from(cookie),
            header: Arc::from(header),
            checker: Arc::new(move |req, token| Box::pin(checker(req, token))),
        }
    }

    /// Read the CSRF header, rejecting duplicated or malformed values.
    fn get_safe_header<'a>(req: &'a Request, name: &str) -> HeaderToken<'a> {
        let mut values = req.headers().get_all(name).iter();
        let Some(value) = values.next() else {
            return HeaderToken::Missing;
        };
        if values.next().is_some() {
            return HeaderToken::Invalid;
        }
        let Ok(value) = value.to_str() else {
            return HeaderToken::Invalid;
        };
        if value.is_empty() {
            HeaderToken::Empty
        } else {
            HeaderToken::Value(value)
        }
    }

    /// Read a single, non-empty cookie value; `None` when the cookie is missing,
    /// empty, duplicated, or the cookie headers cannot be parsed.
    fn get_safe_cookie(req: &Request, name: &str) -> Option<String> {
        let cookie = crate::cookie::unique_cookie(req.headers(), name)?;
        if cookie.value().is_empty() {
            return None;
        }
        Some(cookie.value().to_owned())
    }

    /// Read a single, non-empty query parameter. Duplicates are rejected instead of
    /// silently picking the first one.
    fn get_safe_param<'a>(req: &'a Request, name: &str) -> Option<Cow<'a, str>> {
        let query = req.uri().query().unwrap_or_default();
        let mut values = form_urlencoded::parse(query.as_bytes())
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value);
        let value = values.next()?;
        if values.next().is_some() || value.is_empty() {
            return None;
        }
        Some(value)
    }

    /// Double-submit check: cookie and header (or query parameter) must both be
    /// present, equal, and accepted by the extra `checker` callback.
    ///
    /// The checker receives a bodyless clone of the request (see
    /// [`clone_request_without_body`]), which is only built after the tokens match.
    pub(crate) fn check(
        &self,
        req: &Request,
        csrf_type: CSRFType,
    ) -> Pin<Box<dyn Future<Output = Result<(), Response>> + Send>> {
        let enforce = !csrf_type.is_disabled() && (csrf_type.is_force() || !req.method().is_safe());
        if !enforce {
            return Box::pin(std::future::ready(Ok(())));
        }

        let Some(cookie) = Self::get_safe_cookie(req, &self.cookie) else {
            return Box::pin(std::future::ready(Err(csrf_failed())));
        };
        let token = match Self::get_safe_header(req, &self.header) {
            HeaderToken::Value(value) => Some(Cow::Borrowed(value)),
            // A duplicated or malformed header must not silently fall back to the
            // query parameter.
            HeaderToken::Invalid => return Box::pin(std::future::ready(Err(csrf_failed()))),
            HeaderToken::Missing | HeaderToken::Empty if csrf_type.is_param() => {
                Self::get_safe_param(req, &self.header)
            }
            HeaderToken::Missing | HeaderToken::Empty => None,
        };
        let Some(token) = token else {
            return Box::pin(std::future::ready(Err(csrf_failed())));
        };
        if !bool::from(token.as_bytes().ct_eq(cookie.as_bytes())) {
            return Box::pin(std::future::ready(Err(csrf_failed())));
        }

        let req = clone_request_without_body(req);
        let token = token.into_owned();
        let checker = self.checker.clone();
        Box::pin(async move {
            match (checker)(req, token).await {
                Ok(true) => Ok(()),
                Ok(false) => Err(csrf_failed()),
                Err(response) => Err(response),
            }
        })
    }
}

/// Build the 400 response for a failed CSRF check.
fn csrf_failed() -> Response {
    (StatusCode::BAD_REQUEST, "CSRF check failed").into_response()
}

/// Clone the request metadata, headers and extensions for the checker callback.
///
/// The body cannot be cloned, so the clone has an empty body; the checker only needs
/// to inspect the request (headers, extensions, URI, method).
pub(crate) fn clone_request_without_body(req: &Request) -> Request {
    let mut cloned = Request::builder()
        .version(req.version())
        .method(req.method().clone())
        .uri(req.uri().clone())
        .body(Body::empty())
        .expect("building a request from valid parts cannot fail");
    *cloned.headers_mut() = req.headers().clone();
    *cloned.extensions_mut() = req.extensions().clone();
    cloned
}

#[cfg(test)]
mod tests {
    use std::{
        future,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    use axum::{
        Router as AxumRouter,
        body::Body,
        http::{HeaderValue, Method, header},
        routing::{get, post},
    };
    use tower::ServiceExt;

    use super::*;
    use crate::router::{Checker, Router, build_router};
    use async_trait::async_trait;

    fn router(method: Method, csrf: CSRFType) -> Router {
        let route = match method {
            Method::GET => get(|| async { StatusCode::OK }),
            Method::POST => post(|| async { StatusCode::OK }),
            other => panic!("unsupported method: {other}"),
        };
        Router {
            path: "/test".to_owned(),
            route,
            checker: None,
            csrf,
        }
    }

    fn get_and_post(csrf: CSRFType) -> Vec<Router> {
        vec![router(Method::GET, csrf), router(Method::POST, csrf)]
    }

    fn checked() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    fn cookie_value() -> &'static str {
        "_csrf=token"
    }

    fn request(method: Method, uri: &str) -> axum::http::Request<Body> {
        axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    fn with_header(
        mut req: axum::http::Request<Body>,
        name: &str,
        value: &str,
    ) -> axum::http::Request<Body> {
        req.headers_mut().insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
        req
    }

    fn append_header(
        mut req: axum::http::Request<Body>,
        name: &str,
        value: &str,
    ) -> axum::http::Request<Body> {
        req.headers_mut().append(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
        req
    }

    fn with_cookie(mut req: axum::http::Request<Body>, cookie: &str) -> axum::http::Request<Body> {
        let name = header::COOKIE;
        req.headers_mut()
            .append(name, HeaderValue::from_str(cookie).unwrap());
        req
    }

    async fn call(
        routers: Vec<Router>,
        checker_ok: bool,
        checked: Arc<AtomicBool>,
        req: axum::http::Request<Body>,
    ) -> StatusCode {
        let mw = Middleware::new("_csrf".to_owned(), "x-csrf".to_owned(), move |_, token| {
            checked.store(true, Ordering::SeqCst);
            future::ready(Ok::<_, Response>(checker_ok && token == "token"))
        });
        let app = AxumRouter::new().nest("/api", build_router(routers, mw));
        app.oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn unsafe_method_without_token_is_rejected() {
        let flag = checked();
        let rsp = call(
            get_and_post(CSRFType::Header),
            true,
            flag.clone(),
            request(Method::POST, "/api/test"),
        )
        .await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn matching_token_passes() {
        let flag = checked();
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn mismatched_token_is_rejected() {
        let flag = checked();
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "other",
        );
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn duplicated_header_is_rejected() {
        let flag = checked();
        let req = append_header(
            append_header(
                with_cookie(request(Method::POST, "/api/test"), cookie_value()),
                "x-csrf",
                "token",
            ),
            "x-csrf",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn checker_can_reject_valid_token() {
        let flag = checked();
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::Header), false, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn safe_method_is_not_checked() {
        let flag = checked();
        let rsp = call(
            get_and_post(CSRFType::Header),
            true,
            flag.clone(),
            request(Method::GET, "/api/test"),
        )
        .await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn force_header_checks_safe_methods() {
        let flag = checked();
        let rsp = call(
            get_and_post(CSRFType::ForceHeader),
            true,
            flag.clone(),
            request(Method::GET, "/api/test"),
        )
        .await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn param_mode_accepts_query_token() {
        let flag = checked();
        let req = with_cookie(
            request(Method::POST, "/api/test?x-csrf=token"),
            cookie_value(),
        );
        let rsp = call(get_and_post(CSRFType::Param), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn disabled_never_checks() {
        let flag = checked();
        let rsp = call(
            get_and_post(CSRFType::Disabled),
            true,
            flag.clone(),
            request(Method::POST, "/api/test"),
        )
        .await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn force_param_checks_safe_methods() {
        let flag = checked();
        let req = with_cookie(
            request(Method::GET, "/api/test?x-csrf=token"),
            cookie_value(),
        );
        let rsp = call(get_and_post(CSRFType::ForceParam), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn param_mode_still_requires_the_cookie() {
        let flag = checked();
        let rsp = call(
            get_and_post(CSRFType::Param),
            true,
            flag.clone(),
            request(Method::POST, "/api/test?x-csrf=token"),
        )
        .await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn param_mode_prefers_a_present_header_over_the_query() {
        let flag = checked();
        let req = with_header(
            with_cookie(
                request(Method::POST, "/api/test?x-csrf=token"),
                cookie_value(),
            ),
            "x-csrf",
            "other",
        );
        let rsp = call(get_and_post(CSRFType::Param), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn empty_header_falls_back_to_the_query() {
        let flag = checked();
        let req = with_header(
            with_cookie(
                request(Method::POST, "/api/test?x-csrf=token"),
                cookie_value(),
            ),
            "x-csrf",
            "",
        );
        let rsp = call(get_and_post(CSRFType::Param), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn empty_header_is_rejected_in_header_mode() {
        let flag = checked();
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "",
        );
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn checker_errors_are_propagated() {
        let mw = Middleware::new("_csrf".to_owned(), "x-csrf".to_owned(), |_, _| async {
            Err::<bool, _>(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        });
        let app = AxumRouter::new().nest("/api", build_router(get_and_post(CSRFType::Header), mw));
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "token",
        );
        let rsp = app.oneshot(req).await.unwrap();
        assert_eq!(rsp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn header_without_cookie_is_rejected() {
        let flag = checked();
        let req = with_header(request(Method::POST, "/api/test"), "x-csrf", "token");
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cookie_without_header_is_rejected() {
        let flag = checked();
        let req = with_cookie(request(Method::POST, "/api/test"), cookie_value());
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn token_comparison_is_case_sensitive_and_exact() {
        for token in ["Token", "TOKEN", "tokenx", "xtoken"] {
            let flag = checked();
            let req = with_header(
                with_cookie(request(Method::POST, "/api/test"), cookie_value()),
                "x-csrf",
                token,
            );
            let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
            assert_eq!(rsp, StatusCode::BAD_REQUEST, "token {token:?}");
            assert!(!flag.load(Ordering::SeqCst), "token {token:?}");
        }
    }

    #[tokio::test]
    async fn header_name_matching_is_case_insensitive() {
        let flag = checked();
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "X-CSRF",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn force_header_accepts_a_valid_token_on_safe_methods() {
        let flag = checked();
        let req = with_header(
            with_cookie(request(Method::GET, "/api/test"), cookie_value()),
            "x-csrf",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::ForceHeader), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn param_mode_does_not_check_safe_methods() {
        let flag = checked();
        let rsp = call(
            get_and_post(CSRFType::Param),
            true,
            flag.clone(),
            request(Method::GET, "/api/test"),
        )
        .await;
        assert_eq!(rsp, StatusCode::OK);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn custom_cookie_and_header_names_are_used() {
        let mw = Middleware::new(
            "csrf_token".to_owned(),
            "x-xsrf-token".to_owned(),
            |_, _| future::ready(Ok::<_, Response>(true)),
        );
        let app = AxumRouter::new().nest("/api", build_router(get_and_post(CSRFType::Header), mw));

        let custom = with_header(
            with_cookie(request(Method::POST, "/api/test"), "csrf_token=token"),
            "x-xsrf-token",
            "token",
        );
        assert_eq!(
            app.clone().oneshot(custom).await.unwrap().status(),
            StatusCode::OK
        );

        // The default names only work when the middleware is configured with them.
        let default = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "token",
        );
        assert_eq!(
            app.oneshot(default).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn checker_receives_the_verified_token() {
        let seen = Arc::new(Mutex::new(None));
        let seen_clone = seen.clone();
        let mw = Middleware::new("_csrf".to_owned(), "x-csrf".to_owned(), move |_, token| {
            let seen = seen_clone.clone();
            async move {
                *seen.lock().unwrap() = Some(token);
                Ok::<_, Response>(true)
            }
        });
        let app = AxumRouter::new().nest("/api", build_router(get_and_post(CSRFType::Header), mw));
        let req = with_header(
            with_cookie(request(Method::POST, "/api/test"), cookie_value()),
            "x-csrf",
            "token",
        );
        let rsp = app.oneshot(req).await.unwrap();
        assert_eq!(rsp.status(), StatusCode::OK);
        assert_eq!(seen.lock().unwrap().as_deref(), Some("token"));
    }

    #[tokio::test]
    async fn duplicate_cookies_are_rejected() {
        let flag = checked();
        let req = with_header(
            with_cookie(
                request(Method::POST, "/api/test"),
                "_csrf=token; _csrf=token",
            ),
            "x-csrf",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::Header), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn duplicate_query_parameters_are_rejected() {
        let flag = checked();
        let req = with_cookie(
            request(Method::POST, "/api/test?x-csrf=token&x-csrf=token"),
            cookie_value(),
        );
        let rsp = call(get_and_post(CSRFType::Param), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn empty_cookie_is_rejected() {
        for csrf in [CSRFType::Header, CSRFType::Param] {
            let flag = checked();
            let req = with_header(
                with_cookie(request(Method::POST, "/api/test"), "_csrf="),
                "x-csrf",
                "",
            );
            let rsp = call(get_and_post(csrf), true, flag.clone(), req).await;
            assert_eq!(rsp, StatusCode::BAD_REQUEST);
            assert!(!flag.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn empty_query_token_is_rejected() {
        let flag = checked();
        let req = with_cookie(request(Method::POST, "/api/test?x-csrf="), cookie_value());
        let rsp = call(get_and_post(CSRFType::Param), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn mixed_empty_and_valid_duplicate_header_is_rejected() {
        let flag = checked();
        let req = append_header(
            append_header(
                with_cookie(
                    request(Method::POST, "/api/test?x-csrf=token"),
                    cookie_value(),
                ),
                "x-csrf",
                "",
            ),
            "x-csrf",
            "token",
        );
        let rsp = call(get_and_post(CSRFType::Param), true, flag.clone(), req).await;
        assert_eq!(rsp, StatusCode::BAD_REQUEST);
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn checker_receives_request_parts() {
        let seen = Arc::new(Mutex::new(None));
        let seen_clone = seen.clone();
        let mw = Middleware::new("_csrf".to_owned(), "x-csrf".to_owned(), move |req, _| {
            let seen = seen_clone.clone();
            async move {
                *seen.lock().unwrap() = Some((
                    req.method().clone(),
                    req.uri().path().to_owned(),
                    req.headers().get("x-custom").is_some(),
                ));
                Ok::<_, Response>(true)
            }
        });
        let app = AxumRouter::new().nest("/api", build_router(get_and_post(CSRFType::Header), mw));
        let req = with_header(
            with_header(
                with_cookie(request(Method::POST, "/api/test"), cookie_value()),
                "x-csrf",
                "token",
            ),
            "x-custom",
            "1",
        );
        let rsp = app.oneshot(req).await.unwrap();
        assert_eq!(rsp.status(), StatusCode::OK);
        // Nested routers strip the nest prefix from the URI seen by the handler/middleware.
        assert_eq!(
            seen.lock().unwrap().clone(),
            Some((Method::POST, "/test".to_owned(), true))
        );
    }

    struct StaticChecker;

    #[async_trait]
    impl Checker for StaticChecker {
        async fn check(&self, req: &mut Request) -> Result<(), Response> {
            assert!(req.headers().get("x-auth-probe").is_some());
            Ok(())
        }
    }

    #[tokio::test]
    async fn checker_can_inspect_request_headers() {
        let mut routers = get_and_post(CSRFType::Disabled);
        if let Some(route) = routers.first_mut() {
            route.checker = Some(Arc::new(StaticChecker));
        }
        let mw = Middleware::new("_csrf".to_owned(), "x-csrf".to_owned(), |_, _| {
            future::ready(Ok::<_, Response>(true))
        });
        let app = AxumRouter::new().nest("/api", build_router(routers, mw));
        let req = with_header(request(Method::POST, "/api/test"), "x-auth-probe", "1");
        assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::OK);
    }
}
