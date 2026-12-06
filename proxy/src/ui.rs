//! Weboberfläche unter /omega/. HTML, CSS, JavaScript und Schriften sind ins Programm
//! eingebettet; die Content-Security-Policy erlaubt dem Browser nur Anfragen an den Proxy selbst.

use axum::{
    Router,
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};

use crate::routes::AppState;

const INDEX: &str = include_str!("../ui/index.html");

/// Eingebettete Dateien: Name, Medientyp, Inhalt
const ASSETS: &[(&str, &str, &[u8])] = &[
    (
        "app.css",
        "text/css; charset=utf-8",
        include_bytes!("../ui/app.css"),
    ),
    (
        "app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../ui/app.js"),
    ),
    (
        "ibm-plex-sans-400.woff2",
        "font/woff2",
        include_bytes!("../ui/fonts/ibm-plex-sans-400.woff2"),
    ),
    (
        "ibm-plex-sans-500.woff2",
        "font/woff2",
        include_bytes!("../ui/fonts/ibm-plex-sans-500.woff2"),
    ),
    (
        "ibm-plex-sans-600.woff2",
        "font/woff2",
        include_bytes!("../ui/fonts/ibm-plex-sans-600.woff2"),
    ),
    (
        "ibm-plex-mono-400.woff2",
        "font/woff2",
        include_bytes!("../ui/fonts/ibm-plex-mono-400.woff2"),
    ),
    (
        "ibm-plex-mono-500.woff2",
        "font/woff2",
        include_bytes!("../ui/fonts/ibm-plex-mono-500.woff2"),
    ),
    (
        "ibm-plex-mono-600.woff2",
        "font/woff2",
        include_bytes!("../ui/fonts/ibm-plex-mono-600.woff2"),
    ),
];

/// Nur Inhalte vom Proxy selbst; keine fremden Schriften, Skripte oder Verbindungen
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data:; \
                   connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/omega", get(|| async { Redirect::permanent("/omega/") }))
        .route("/omega/", get(index))
        .route("/omega/assets/{name}", get(asset))
}

fn security_headers() -> [(header::HeaderName, &'static str); 4] {
    [
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ]
}

/// Die Seite trägt die Sprache der Installation; mit ihr startet die Oberfläche, bis sie die des
/// Kontos kennt
async fn index() -> Response {
    let lang = crate::i18n::Lang::install();
    (
        security_headers(),
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        INDEX.replacen(
            "<html lang=\"de\">",
            &format!("<html lang=\"{}\">", lang.code()),
            1,
        ),
    )
        .into_response()
}

async fn asset(Path(name): Path<String>) -> Response {
    // Sprachdateien: lang-<code>.json
    if let Some(lang) = name
        .strip_prefix("lang-")
        .and_then(|n| n.strip_suffix(".json"))
        .and_then(crate::i18n::Lang::parse)
        .filter(|l| name == format!("lang-{}.json", l.code()))
    {
        return (
            security_headers(),
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            lang.json(),
        )
            .into_response();
    }
    match ASSETS.iter().find(|(n, _, _)| *n == name) {
        Some((_, mime, body)) => (
            security_headers(),
            [
                (header::CONTENT_TYPE, *mime),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            *body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Die Oberfläche lädt nichts von fremden Rechnern: keine Schriften, Skripte, Bilder oder PDFs.
    /// Adressen kommen nur als Text vor, den der Browser nicht abruft.
    #[test]
    fn ui_contains_no_foreign_addresses() {
        // SVG-Namensraum (kein Abruf) und $schema im erzeugten opencode.json (nur Text zum Kopieren)
        const TEXT_ONLY: [&str; 2] = [
            "http://www.w3.org/2000/svg",
            "https://opencode.ai/config.json",
        ];
        let text_assets = ASSETS
            .iter()
            .filter(|(_, mime, _)| mime.starts_with("text/"))
            .map(|(name, _, body)| (*name, std::str::from_utf8(body).unwrap()));
        for (name, text) in std::iter::once(("index.html", INDEX)).chain(text_assets) {
            for scheme in ["http://", "https://", "//fonts.", "//cdn"] {
                for (at, _) in text.match_indices(scheme) {
                    let rest = &text[at..];
                    assert!(
                        TEXT_ONLY.iter().any(|ok| rest.starts_with(ok)),
                        "{name}: fremde Adresse {}",
                        rest.chars().take(60).collect::<String>()
                    );
                }
            }
        }
        let css = std::str::from_utf8(ASSETS.iter().find(|(n, _, _)| *n == "app.css").unwrap().2)
            .unwrap();
        for (at, _) in css.match_indices("url(") {
            assert!(
                css[at + 4..].starts_with("/omega/assets/"),
                "app.css: {}",
                &css[at..at + 40]
            );
        }
        assert!(
            !css.contains("@import"),
            "app.css lädt kein weiteres Stylesheet"
        );
    }

    /// Selbst wenn doch einmal eine fremde Adresse hineinrutscht, blockt der Browser sie.
    #[test]
    fn csp_allows_only_the_proxy_itself() {
        assert!(CSP.starts_with("default-src 'none';"));
        for directive in CSP.split(';').map(str::trim) {
            let mut parts = directive.split_whitespace();
            let name = parts.next().unwrap();
            for source in parts {
                assert!(
                    ["'self'", "'none'", "data:"].contains(&source),
                    "{name} erlaubt {source}"
                );
            }
        }
    }
}
