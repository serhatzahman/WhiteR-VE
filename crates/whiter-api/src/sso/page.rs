//! The few words people see in their browser at the end of a sign-in.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use uuid::Uuid;

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{margin:0;min-height:100dvh;display:grid;place-items:center;\
font:16px/1.5 system-ui,sans-serif;background:Canvas;color:CanvasText}\
main{max-width:26rem;padding:2rem}\
h1{font-size:1.375rem;line-height:1.3;margin:0 0 .75rem}\
p{margin:0 0 1.25rem}\
.code{font:600 2rem/1.2 ui-monospace,monospace;letter-spacing:.08em}\
button{font:inherit;font-weight:600;min-height:48px;padding:0 1.5rem;border:0;\
border-radius:8px;background:CanvasText;color:Canvas;cursor:pointer}\
button:focus-visible{outline:3px solid Highlight;outline-offset:2px}";

/// The pages know two languages, like everything else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Language {
    English,
    Turkish,
}

impl Language {
    pub(super) fn of(headers: &HeaderMap) -> Self {
        let wanted = headers.get(header::ACCEPT_LANGUAGE);
        let wanted = wanted.and_then(|value| value.to_str().ok());
        if wanted.is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("tr")) {
            Self::Turkish
        } else {
            Self::English
        }
    }

    fn pick(self, english: &'static str, turkish: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::Turkish => turkish,
        }
    }
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// `body` is HTML.
fn page(status: StatusCode, language: Language, title: &str, body: &str) -> Response {
    let nonce = Uuid::new_v4().simple();
    let code = language.pick("en", "tr");
    let html = format!(
        "<!doctype html><html lang=\"{code}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title} - WhiteR VE</title><style nonce=\"{nonce}\">{STYLE}</style></head>\
         <body><main><h1>{title}</h1>{body}</main></body></html>"
    );
    let policy = format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; form-action 'self'; \
         base-uri 'none'; frame-ancestors 'none'"
    );
    let mut response = (status, Html(html)).into_response();
    let headers = response.headers_mut();
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// Asks whether the program that waits is the one in front of the person. Otherwise somebody
/// could send a link and be let in by those who follow it.
pub(super) fn confirm(language: Language, code: &str, username: &str, action: &str) -> Response {
    let title = language.pick(
        "Is this code in your app?",
        "Uygulamanızda bu kod mu yazıyor?",
    );
    let text = language.pick(
        "Continue only if you have just started to sign in and the app shows the same code.",
        "Yalnızca girişi az önce siz başlattıysanız ve uygulama aynı kodu gösteriyorsa devam edin.",
    );
    let account = language.pick("Account", "Hesap");
    let button = language.pick("The code is the same", "Kod aynı");
    let body = format!(
        "<p class=\"code\">{}</p><p>{text}</p><p>{account}: {}</p>\
         <form method=\"post\" action=\"{}\"><button>{button}</button></form>",
        escape(code),
        escape(username),
        escape(action),
    );
    page(StatusCode::OK, language, title, &body)
}

pub(super) fn done(language: Language) -> Response {
    let title = language.pick("Done", "Tamam");
    let text = language.pick(
        "You can close this window and return to the app.",
        "Bu pencereyi kapatıp uygulamaya dönebilirsiniz.",
    );
    page(StatusCode::OK, language, title, &format!("<p>{text}</p>"))
}

pub(super) fn failed(language: Language, reason: &str) -> Response {
    let title = language.pick("The sign-in did not work", "Giriş yapılamadı");
    let again = language.pick(
        "Close this window and try again.",
        "Bu pencereyi kapatıp yeniden deneyin.",
    );
    let body = format!("<p>{}</p><p>{again}</p>", escape(reason));
    page(StatusCode::FORBIDDEN, language, title, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_from_outside_becomes_html() {
        assert_eq!(
            escape("<a href=\"x\">'&"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;"
        );
    }

    #[test]
    fn the_browser_chooses_the_language() {
        for (value, expected) in [
            ("tr-TR,tr;q=0.9,en;q=0.8", Language::Turkish),
            ("en-US,tr;q=0.5", Language::English),
        ] {
            let headers =
                HeaderMap::from_iter([(header::ACCEPT_LANGUAGE, HeaderValue::from_static(value))]);
            assert_eq!(Language::of(&headers), expected);
        }
        assert_eq!(Language::of(&HeaderMap::new()), Language::English);
    }
}
