//! Middleware to add security headers to every response.
//!
//! Layer the app with [`SecurityHeader::default().build()`](SecurityHeader::build) and
//! customize fields or enable HSTS (see [`SecurityHeader::set_default_hsts`]) as needed.
//!
//! # Per-route configuration
//!
//! Security headers are deliberately **not** installed by the request middleware: different
//! routes often need different policies (e.g. a stricter CSP for APIs, or
//! `X-Frame-Options` only on page routes). [`SecurityHeaderLayer`] is a regular Tower
//! layer, so it can be applied globally or to nested routers / route groups with
//! different [`SecurityHeader`] configurations:
//!
//! ```rust
//! use axum_cloud::{
//!     axum::{Router, routing::get},
//!     security::SecurityHeader,
//! };
//!
//! let mut api_header = SecurityHeader::default();
//! api_header.content_security_policy = "default-src 'none'".to_owned();
//! let api: Router = Router::new()
//!     .route("/ping", get(|| async { "pong" }))
//!     .layer(api_header.build());
//!
//! // `SecurityHeaderLayer` does not overwrite headers already present on the response,
//! // so the `/api` group keeps its own headers while other routes use the defaults.
//! let app: Router = Router::new()
//!     .route("/", get(|| async { "page" }))
//!     .nest("/api", api)
//!     .layer(SecurityHeader::default().build());
//! ```
use std::{
    fmt::{self, Display},
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::{
    extract::Request,
    http::{HeaderName, HeaderValue, header},
    response::Response,
};
use tower::{Layer, Service};

/// Value of the `Referrer-Policy` header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug)]
pub enum RefererPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    Origin,
    OriginWhenCrossOrigin,
    SameOrigin,
    StrictOrigin,
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl Display for RefererPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RefererPolicy::NoReferrer => "no-referrer",
            RefererPolicy::NoReferrerWhenDowngrade => "no-referrer-when-downgrade",
            RefererPolicy::Origin => "origin",
            RefererPolicy::OriginWhenCrossOrigin => "origin-when-cross-origin",
            RefererPolicy::SameOrigin => "same-origin",
            RefererPolicy::StrictOrigin => "strict-origin",
            RefererPolicy::StrictOriginWhenCrossOrigin => "strict-origin-when-cross-origin",
            RefererPolicy::UnsafeUrl => "unsafe-url",
        })
    }
}

/// Value of the `X-Frame-Options` header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug)]
pub enum XFrameOptions {
    Deny,
    SameOrigin,
}

impl Display for XFrameOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            XFrameOptions::Deny => "DENY",
            XFrameOptions::SameOrigin => "SAMEORIGIN",
        })
    }
}

/// Value of the `Cross-Origin-Opener-Policy` header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug)]
pub enum CrossOriginOpenerPolicy {
    UnsafeNone,
    SameOriginAllowPopups,
    SameOrigin,
}

impl Display for CrossOriginOpenerPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CrossOriginOpenerPolicy::UnsafeNone => "unsafe-none",
            CrossOriginOpenerPolicy::SameOriginAllowPopups => "same-origin-allow-popups",
            CrossOriginOpenerPolicy::SameOrigin => "same-origin",
        })
    }
}

/// Value of the `Strict-Transport-Security` (HSTS) header. The payload is `max-age` in
/// seconds; variants add the `includeSubDomains` / `preload` directives.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug)]
pub enum StrictTransportSecurity {
    MaxAge(u32),
    IncludeSubDomains(u32),
    Preload(u32),
}

impl Display for StrictTransportSecurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StrictTransportSecurity::MaxAge(x) => write!(f, "max-age={x}"),
            StrictTransportSecurity::IncludeSubDomains(x) => {
                write!(f, "max-age={x}; includeSubDomains")
            }
            StrictTransportSecurity::Preload(x) => {
                write!(f, "max-age={x}; includeSubDomains; preload")
            }
        }
    }
}

/// Security headers applied to every response by [`SecurityHeader::build`].
///
/// # Strict-Transport-Security
///
/// HSTS is **opt-in**: [`Default`] leaves it unset because sending it over plain HTTP
/// would lock clients out of the site. Call [`SecurityHeader::set_default_hsts`] on
/// HTTPS deployments; it sets `max-age=31536000; includeSubDomains; preload`. Only use
/// `preload` once you are ready for the domain to be added to browser preload lists.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug)]
pub struct SecurityHeader {
    /// Value of the `Referrer-Policy` header.
    pub referer_policy: RefererPolicy,
    /// Value of the `X-Frame-Options` header.
    pub x_frame_options: XFrameOptions,
    /// Value of the `Cross-Origin-Opener-Policy` header.
    pub cross_origin_opener_policy: CrossOriginOpenerPolicy,
    /// Value of the `Content-Security-Policy` header.
    pub content_security_policy: String,
    /// Value of the `Strict-Transport-Security` header; `None` omits it.
    ///
    /// See [`Self::set_default_hsts`] for the recommended one-year policy.
    pub strict_transport_security: Option<StrictTransportSecurity>,
}

impl Default for SecurityHeader {
    fn default() -> Self {
        Self {
            referer_policy: RefererPolicy::StrictOriginWhenCrossOrigin,
            x_frame_options: XFrameOptions::Deny,
            cross_origin_opener_policy: CrossOriginOpenerPolicy::SameOrigin,
            content_security_policy: String::from(
                "default-src 'none'; script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            ),
            strict_transport_security: None,
        }
    }
}

impl SecurityHeader {
    /// Set default HSTS to 1 year, includeSubDomains and preload.
    ///
    /// `max-age=31536000; includeSubDomains; preload`
    pub fn set_default_hsts(&mut self) {
        self.strict_transport_security = Some(StrictTransportSecurity::Preload(31536000));
    }

    /// Build the security header layer, returning an error if a configured header value
    /// is invalid (e.g. the CSP contains control characters).
    pub fn try_build(self) -> Result<SecurityHeaderLayer, header::InvalidHeaderValue> {
        let pair = |name: &'static str, value: &str| {
            Ok((HeaderName::from_static(name), HeaderValue::from_str(value)?))
        };
        let mut headers = vec![
            pair("x-content-type-options", "nosniff")?,
            pair("referrer-policy", &self.referer_policy.to_string())?,
            pair("x-frame-options", &self.x_frame_options.to_string())?,
            pair(
                "cross-origin-opener-policy",
                &self.cross_origin_opener_policy.to_string(),
            )?,
            pair("content-security-policy", &self.content_security_policy)?,
        ];
        if let Some(hsts) = self.strict_transport_security {
            headers.push(pair("strict-transport-security", &hsts.to_string())?);
        }
        Ok(SecurityHeaderLayer {
            headers: Arc::from(headers),
        })
    }

    /// Build the security header layer.
    ///
    /// # Panics
    ///
    /// Panics if a configured header value is invalid; use [`Self::try_build`] to handle
    /// the error instead.
    pub fn build(self) -> SecurityHeaderLayer {
        self.try_build()
            .expect("invalid security header value in SecurityHeader configuration")
    }
}

/// Tower layer adding the configured security headers to every response.
///
/// Headers already present on the response (e.g. set by a handler) are left untouched.
#[derive(Clone)]
pub struct SecurityHeaderLayer {
    headers: Arc<[(HeaderName, HeaderValue)]>,
}

impl<S> Layer<S> for SecurityHeaderLayer {
    type Service = SecurityHeaderService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        SecurityHeaderService {
            inner,
            headers: self.headers.clone(),
        }
    }
}

/// Tower service created by [`SecurityHeaderLayer`].
#[derive(Clone)]
pub struct SecurityHeaderService<S> {
    inner: S,
    headers: Arc<[(HeaderName, HeaderValue)]>,
}

impl<S> Service<Request> for SecurityHeaderService<S>
where
    S: Service<Request, Response = Response> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        let headers = self.headers.clone();
        let fut = self.inner.call(req);
        Box::pin(async move {
            let mut response = fut.await?;
            for (name, value) in headers.iter() {
                if !response.headers().contains_key(name) {
                    response.headers_mut().insert(name.clone(), value.clone());
                }
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::Body,
        http::{Request as HttpRequest, StatusCode},
        response::IntoResponse,
        routing::get,
    };
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn header_values_are_formatted() {
        assert_eq!(RefererPolicy::NoReferrer.to_string(), "no-referrer");
        assert_eq!(
            RefererPolicy::StrictOriginWhenCrossOrigin.to_string(),
            "strict-origin-when-cross-origin"
        );
        assert_eq!(XFrameOptions::Deny.to_string(), "DENY");
        assert_eq!(XFrameOptions::SameOrigin.to_string(), "SAMEORIGIN");
        assert_eq!(
            CrossOriginOpenerPolicy::UnsafeNone.to_string(),
            "unsafe-none"
        );
        assert_eq!(
            CrossOriginOpenerPolicy::SameOriginAllowPopups.to_string(),
            "same-origin-allow-popups"
        );
        assert_eq!(
            StrictTransportSecurity::MaxAge(60).to_string(),
            "max-age=60"
        );
        assert_eq!(
            StrictTransportSecurity::IncludeSubDomains(60).to_string(),
            "max-age=60; includeSubDomains"
        );
        assert_eq!(
            StrictTransportSecurity::Preload(60).to_string(),
            "max-age=60; includeSubDomains; preload"
        );
    }

    async fn headers_of(security: SecurityHeader) -> Response {
        headers_of_app(
            security,
            Router::new().route("/", get(|| async { StatusCode::OK })),
        )
        .await
    }

    async fn headers_of_app(security: SecurityHeader, app: Router) -> Response {
        let app = app.layer(security.build());
        let req = HttpRequest::builder().uri("/").body(Body::empty()).unwrap();
        app.oneshot(req).await.unwrap()
    }

    fn header_str<'a>(rsp: &'a Response, name: &str) -> Option<&'a str> {
        rsp.headers().get(name).and_then(|v| v.to_str().ok())
    }

    #[tokio::test]
    async fn default_headers_are_applied() {
        let rsp = headers_of(SecurityHeader::default()).await;

        assert_eq!(header_str(&rsp, "x-content-type-options"), Some("nosniff"));
        assert_eq!(
            header_str(&rsp, "referrer-policy"),
            Some("strict-origin-when-cross-origin")
        );
        assert_eq!(header_str(&rsp, "x-frame-options"), Some("DENY"));
        assert_eq!(
            header_str(&rsp, "cross-origin-opener-policy"),
            Some("same-origin")
        );
        // HSTS is opt-in.
        assert!(rsp.headers().get("strict-transport-security").is_none());
    }

    #[tokio::test]
    async fn default_hsts_is_opt_in() {
        let mut security = SecurityHeader::default();
        security.set_default_hsts();
        let rsp = headers_of(security).await;

        assert_eq!(
            header_str(&rsp, "strict-transport-security"),
            Some("max-age=31536000; includeSubDomains; preload")
        );
    }

    #[tokio::test]
    async fn default_content_security_policy_is_applied() {
        let rsp = headers_of(SecurityHeader::default()).await;

        assert_eq!(
            header_str(&rsp, "content-security-policy"),
            Some(
                "default-src 'none'; script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
            )
        );
    }

    #[tokio::test]
    async fn custom_configuration_is_applied() {
        let security = SecurityHeader {
            referer_policy: RefererPolicy::NoReferrer,
            x_frame_options: XFrameOptions::SameOrigin,
            cross_origin_opener_policy: CrossOriginOpenerPolicy::UnsafeNone,
            content_security_policy: "default-src 'self'".to_owned(),
            strict_transport_security: Some(StrictTransportSecurity::MaxAge(60)),
        };

        let rsp = headers_of(security).await;

        assert_eq!(header_str(&rsp, "referrer-policy"), Some("no-referrer"));
        assert_eq!(header_str(&rsp, "x-frame-options"), Some("SAMEORIGIN"));
        assert_eq!(
            header_str(&rsp, "cross-origin-opener-policy"),
            Some("unsafe-none")
        );
        assert_eq!(
            header_str(&rsp, "content-security-policy"),
            Some("default-src 'self'")
        );
        assert_eq!(
            header_str(&rsp, "strict-transport-security"),
            Some("max-age=60")
        );
    }

    #[tokio::test]
    async fn handler_headers_take_precedence() {
        let app = Router::new().route(
            "/",
            get(|| async {
                let mut rsp = StatusCode::OK.into_response();
                rsp.headers_mut()
                    .insert("referrer-policy", HeaderValue::from_static("custom"));
                rsp
            }),
        );
        let rsp = headers_of_app(SecurityHeader::default(), app).await;

        assert_eq!(header_str(&rsp, "referrer-policy"), Some("custom"));
        // Other headers are still added.
        assert_eq!(header_str(&rsp, "x-frame-options"), Some("DENY"));
    }

    #[tokio::test]
    async fn unmatched_routes_get_the_headers() {
        let app = SecurityHeader::default()
            .build()
            .layer(Router::new().route("/", get(|| async { StatusCode::OK })));
        let req = HttpRequest::builder()
            .uri("/missing")
            .body(Body::empty())
            .unwrap();
        let rsp = app.oneshot(req).await.unwrap();

        assert_eq!(rsp.status(), StatusCode::NOT_FOUND);
        assert!(rsp.headers().contains_key("content-security-policy"));
        assert_eq!(header_str(&rsp, "x-content-type-options"), Some("nosniff"));
    }

    #[tokio::test]
    async fn error_responses_also_get_the_headers() {
        let app = Router::new().route("/", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }));
        let rsp = headers_of_app(SecurityHeader::default(), app).await;

        assert_eq!(rsp.status().as_u16(), 500);
        assert_eq!(header_str(&rsp, "x-content-type-options"), Some("nosniff"));
    }

    #[test]
    fn invalid_content_security_policy_is_rejected() {
        let security = SecurityHeader {
            content_security_policy: "bad\r\nvalue".to_owned(),
            ..Default::default()
        };
        assert!(security.try_build().is_err());
    }
}
