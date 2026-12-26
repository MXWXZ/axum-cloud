//! Request-cookie helpers shared by the CSRF (and session) middlewares.
use axum::http::{HeaderMap, header};
use cookie::Cookie;

/// Return the single cookie named `name`.
///
/// Returns `None` when the cookie is missing, duplicated, or a `Cookie` header cannot
/// be parsed. Rejecting duplicates prevents cookie shadowing, where a second cookie
/// with the same name would otherwise silently win or lose depending on the parser.
/// The value is returned as-is; each caller applies its own policy.
pub(crate) fn unique_cookie(headers: &HeaderMap, name: &str) -> Option<Cookie<'static>> {
    let mut found: Option<Cookie<'static>> = None;
    for value in headers.get_all(header::COOKIE) {
        let value = value.to_str().ok()?;
        for cookie in Cookie::split_parse(value) {
            let cookie = cookie.ok()?;
            if cookie.name() == name {
                if found.is_some() {
                    return None;
                }
                found = Some(cookie.into_owned());
            }
        }
    }
    found
}
