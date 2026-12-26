//! Internationalization: load locale files at compile time and translate with
//! [`t!`](macro@crate::t).
//!
//! # Example
//!
//! ```rust
//! use axum_cloud::i18n::Locale;
//! use axum_cloud::{map, t};
//!
//! let locale = Locale::new("en-US").add_locale(map! {
//!     "en-US.greeting" => "Hello, %{name}!",
//!     "zh-CN.greeting" => "你好，%{name}！",
//! });
//!
//! assert_eq!(t!(locale, "greeting", name = "Axum"), "Hello, Axum!");
//! assert_eq!(
//!     t!(locale, "greeting", "zh-CN", name = "Axum"),
//!     "你好，Axum！"
//! );
//! ```
use std::{collections::BTreeMap, future::Future, sync::Arc};

pub use axum_cloud_codegen::i18n;

tokio::task_local! {
    /// Per-request translation context: the shared state (for `state.locale`) and the
    /// request language resolved by `request::Middleware`.
    static REQUEST_LOCALE: (Arc<crate::state::GlobalState>, String);
}

/// Run `fut` with the request locale context available to [`translate`].
pub(crate) fn scope<F>(
    state: Arc<crate::state::GlobalState>,
    lang: String,
    fut: F,
) -> impl Future<Output = F::Output>
where
    F: Future,
{
    REQUEST_LOCALE.scope((state, lang), fut)
}

/// Translate `message` with the current request locale.
///
/// Returns `message` unchanged when translation is disabled or when no request locale
/// context is active (e.g. the response was built outside the middleware).
pub fn translate(message: &str, translate: bool) -> String {
    if !translate {
        return message.to_owned();
    }
    REQUEST_LOCALE
        .try_with(|(state, lang)| translate_with(&state.locale, lang, message, true))
        .unwrap_or_else(|_| message.to_owned())
}

/// Translate `message` with an explicit locale and language.
pub(crate) fn translate_with(
    locale: &Locale,
    lang: &str,
    message: &str,
    translate: bool,
) -> String {
    if translate {
        crate::t!(locale, message, lang)
    } else {
        message.to_owned()
    }
}

/// Get I18n text.
///
/// Without a locale argument the default locale of the [`Locale`] is used. Variables
/// are substituted for `%{name}` placeholders in the translated text in a single pass;
/// the same name may be supplied for either the default locale or an explicit locale.
///
/// ```rust
/// use axum_cloud::i18n::Locale;
/// use axum_cloud::{map, t};
///
/// let locale = Locale::new("en-US").add_locale(map! {
///     "en-US.greeting" => "Hello, %{name}!",
///     "zh-CN.greeting" => "你好，%{name}！",
/// });
///
/// // Default locale's text
/// t!(locale, "greeting");
/// // With variables
/// t!(locale, "greeting", name = "Jason");
/// // A specific locale's text
/// t!(locale, "greeting", "zh-CN");
/// // With locale and variables
/// t!(locale, "greeting", "zh-CN", name = "Jason");
/// ```
#[macro_export]
macro_rules! t {
    ($l:expr, $key:expr) => {{
        let locale = &$l;
        locale.translate(&locale.default, $key)
    }};

    ($l:expr, $key:expr, $($var_name:tt = $var_val:expr),+ $(,)?) => {{
        let locale = &$l;
        let message = locale.translate(&locale.default, $key);
        $crate::i18n::replace_placeholders(
            &message,
            &[$((stringify!($var_name), ::std::string::ToString::to_string(&$var_val))),+],
        )
    }};

    ($l:expr, $key:expr, $locale:expr) => {{
        let locale = &$l;
        locale.translate($locale, $key)
    }};

    ($l:expr, $key:expr, $locale:expr, $($var_name:tt = $var_val:expr),+ $(,)?) => {{
        let locale = &$l;
        let message = locale.translate($locale, $key);
        $crate::i18n::replace_placeholders(
            &message,
            &[$((stringify!($var_name), ::std::string::ToString::to_string(&$var_val))),+],
        )
    }};
}

/// Make map creation easier.
///
/// Builds a [`std::collections::BTreeMap`]. At least one key-value pair is required.
///
/// # Examples
///
/// ```
/// use axum_cloud::map;
/// let val = map!{"key" => "value"};
/// assert_eq!(val.get("key"), Some(&"value"));
/// ```
#[macro_export]
macro_rules! map {
    {$($key:expr => $value:expr),+ $(,)?} => {{
        let mut m = ::std::collections::BTreeMap::new();
        $(
            m.insert($key, $value);
        )+
        m
    }};
}

/// Replace `%{name}` placeholders in `message` in a single pass.
///
/// Unknown or malformed placeholders are left untouched. Replacement values are never
/// scanned again, so a value containing `%{...}` cannot trigger further substitution.
#[doc(hidden)]
pub fn replace_placeholders(message: &str, vars: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(start) = rest.find("%{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let name = &after[..end];
            if let Some((_, value)) = vars.iter().find(|(key, _)| *key == name) {
                out.push_str(value);
            } else {
                out.push_str("%{");
                out.push_str(name);
                out.push('}');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str("%{");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Translation table plus the default locale used as fallback.
///
/// Load translations at compile time with `Locale::new("en-US").add_locale(i18n!("locale"))`
/// and translate with the [`t!`](macro@crate::t) macro.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug)]
pub struct Locale {
    /// Flattened map of `"locale.key"` to translated text.
    pub locale: BTreeMap<String, String>,
    /// Default locale identifier, e.g. `en-US`.
    pub default: String,
}

impl Locale {
    /// Create a locale table with `default` as the fallback locale.
    pub fn new<S: Into<String>>(default: S) -> Self {
        Self {
            locale: BTreeMap::new(),
            default: default.into(),
        }
    }

    /// Add new locale items.
    pub fn add_locale<S: Into<String>>(mut self, l: BTreeMap<S, S>) -> Self {
        self.locale
            .extend(l.into_iter().map(|(a, b)| (a.into(), b.into())));
        self
    }

    /// Translate string.
    /// - Fallback to default language if not exist.
    /// - Again fallback to `key` if still not found.
    pub fn translate<S1: AsRef<str>, S2: AsRef<str>>(&self, locale: S1, key: S2) -> String {
        let locale = locale.as_ref();
        let key = key.as_ref();
        let mut lookup = String::with_capacity(locale.len() + key.len() + 1);
        lookup.push_str(locale);
        lookup.push('.');
        lookup.push_str(key);
        if let Some(value) = self.locale.get(lookup.as_str()) {
            return value.clone();
        }
        if locale == self.default {
            return key.to_owned();
        }
        lookup.clear();
        lookup.push_str(&self.default);
        lookup.push('.');
        lookup.push_str(key);
        self.locale
            .get(lookup.as_str())
            .cloned()
            .unwrap_or_else(|| key.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locale() -> Locale {
        Locale::new("en-US").add_locale(crate::map! {
            "en-US.greeting" => "Hello",
            "en-US.welcome" => "Hello, %{name}!",
            "zh-CN.greeting" => "你好",
            "zh-CN.only_zh" => "只有中文"
        })
    }

    #[test]
    fn translate_falls_back_to_default_then_key() {
        let locale = locale();

        assert_eq!(locale.translate("en-US", "greeting"), "Hello");
        assert_eq!(locale.translate("zh-CN", "greeting"), "你好");

        // Unknown locale falls back to the default locale.
        assert_eq!(locale.translate("de-DE", "greeting"), "Hello");
        // Known locale missing the key also falls back to the default locale.
        assert_eq!(locale.translate("zh-CN", "welcome"), "Hello, %{name}!");
        // Missing in the default locale falls back to the key itself.
        assert_eq!(locale.translate("en-US", "missing"), "missing");
    }

    #[test]
    fn t_macro_uses_default_or_explicit_locale() {
        let locale = locale();

        assert_eq!(crate::t!(locale, "greeting"), "Hello");
        assert_eq!(crate::t!(locale, "greeting", "zh-CN"), "你好");
        assert_eq!(crate::t!(locale, "missing"), "missing");
    }

    #[test]
    fn t_macro_substitutes_variables() {
        let locale = locale();

        assert_eq!(
            crate::t!(locale, "welcome", name = "Jason"),
            "Hello, Jason!"
        );
        assert_eq!(
            crate::t!(locale, "welcome", "en-US", name = "Jason"),
            "Hello, Jason!"
        );
        // Unknown placeholders are left untouched.
        assert_eq!(crate::t!(locale, "welcome", other = "x"), "Hello, %{name}!");
    }

    #[test]
    fn t_macro_accepts_non_string_values() {
        let locale = Locale::new("en-US").add_locale(crate::map! {
            "en-US.count" => "%{count} items"
        });

        assert_eq!(crate::t!(locale, "count", count = 3), "3 items");
    }

    #[test]
    fn t_macro_does_not_cascade_replacements() {
        let locale = Locale::new("en-US").add_locale(crate::map! {
            "en-US.pair" => "%{a} %{b}"
        });

        // `a`'s value contains the `%{b}` placeholder, but it must not be replaced again.
        assert_eq!(crate::t!(locale, "pair", a = "%{b}", b = "x"), "%{b} x");
    }

    #[test]
    fn replace_placeholders_keeps_unknown_and_malformed_placeholders() {
        assert_eq!(
            replace_placeholders("a %{x} b %{y}", &[("x", "1".to_owned())]),
            "a 1 b %{y}"
        );
        assert_eq!(replace_placeholders("tail %{", &[]), "tail %{");
        assert_eq!(replace_placeholders("%{x", &[("x", "1".to_owned())]), "%{x");
    }

    #[test]
    fn map_macro_builds_sorted_map() {
        let m = crate::map! {"b" => 2, "a" => 1};
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(m["a"], 1);
    }

    #[test]
    fn add_locale_overwrites_existing_entries() {
        let locale = Locale::new("en-US")
            .add_locale(crate::map! {"en-US.key" => "first"})
            .add_locale(crate::map! {"en-US.key" => "second"});

        assert_eq!(locale.translate("en-US", "key"), "second");
    }

    #[test]
    fn t_macro_replaces_every_occurrence_literally() {
        let locale = Locale::new("en-US").add_locale(crate::map! {
            "en-US.eq" => "%{a} + %{a} = %{b}"
        });

        // Replacement is literal: `$`, `%` and braces in values are not special.
        assert_eq!(
            crate::t!(locale, "eq", a = "$1%{}", b = "2"),
            "$1%{} + $1%{} = 2"
        );
        // All variables must be supplied by the caller; extra ones are ignored.
        assert_eq!(
            crate::t!(locale, "eq", a = "x", b = "y", unused = "z"),
            "x + x = y"
        );
    }

    #[test]
    fn empty_default_locale_falls_back_to_the_key() {
        let locale = Locale::new("");

        assert_eq!(locale.translate("", "missing"), "missing");
        assert_eq!(locale.translate("zh-CN", "missing"), "missing");
    }

    #[test]
    fn map_macro_keeps_the_last_duplicate() {
        let m = crate::map! {"a" => 1, "a" => 2};
        assert_eq!(m["a"], 2);
        assert_eq!(m.len(), 1);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn locale_roundtrips_through_serde() {
        let locale = locale();
        let json = serde_json::to_string(&locale).unwrap();
        let decoded: Locale = serde_json::from_str(&json).unwrap();

        assert_eq!(decoded.default, "en-US");
        assert_eq!(decoded.translate("zh-CN", "greeting"), "你好");
    }

    #[tokio::test]
    async fn translate_uses_the_scoped_request_locale() {
        let state = Arc::new(crate::state::GlobalState {
            locale: locale(),
            ..Default::default()
        });

        // Outside any request context the message is left unchanged.
        assert_eq!(translate("greeting", true), "greeting");

        let out = scope(state.clone(), "zh-CN".to_owned(), async {
            (translate("greeting", true), translate("greeting", false))
        })
        .await;
        assert_eq!(out, ("你好".to_owned(), "greeting".to_owned()));

        // Unknown languages fall back to the default locale.
        let out = scope(state, "de-DE".to_owned(), async {
            translate("greeting", true)
        })
        .await;
        assert_eq!(out, "Hello");
    }
}
