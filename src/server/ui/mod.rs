//! Built-in browser UI for `bonsai serve`: static assets embedded in the
//! binary. The assets hold no secrets and are served without a bearer token,
//! behind the same Host policy as the API. Everything the page does goes
//! through the authenticated API; this module grants no authority.
pub(crate) mod launch;

use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::http::Api;

/// One embedded file, addressed by its exact request path.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Asset {
    pub(crate) path: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) body: &'static [u8],
    pub(crate) gzip: &'static [u8],
    pub(crate) etag: &'static str,
    pub(crate) gzip_etag: &'static str,
}

#[cfg(test)]
const JS: &str = "text/javascript; charset=utf-8";

// Cargo generates this registry from the optimized, validated source modules.
include!(concat!(env!("OUT_DIR"), "/ui-assets.rs"));

/// Strict policy: own-origin scripts, styles and API calls only. No inline
/// script, no framing, no form posts, no plugin content.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
                   img-src 'self' data: blob:; connect-src 'self'; font-src 'self'; \
                   base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Looks up an embedded asset by request path.
pub(crate) fn find(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|asset| asset.path == path)
}

/// Where a page opened by `bonsai web` exchanges its launch code for a token.
pub(crate) const LAUNCH_PATH: &str = "/ui/launch";
const LAUNCH_BODY_LIMIT: usize = 1024;

/// True when a request path belongs to the UI rather than the API.
pub(crate) fn is_ui_path(path: &str) -> bool {
    path == "/"
        || path == "/settings"
        || path == "/plans"
        || path.starts_with("/plans/")
        || path.starts_with("/ui/")
        || path.starts_with(SESSION_ROUTE)
}

const SESSION_ROUTE: &str = "/s/";

/// Settings and session deep links serve the page; the script reads the path.
/// Anything else under `/s/` is not found.
fn is_page_route(path: &str) -> bool {
    if path == "/settings" {
        return true;
    }
    if path == "/plans" {
        return true;
    }
    if let Some(id) = path.strip_prefix("/plans/") {
        return (1..=16).contains(&id.len())
            && !id.starts_with('0')
            && id.bytes().all(|byte| byte.is_ascii_digit());
    }
    let Some(rest) = path.strip_prefix(SESSION_ROUTE) else {
        return false;
    };
    let id = rest
        .strip_suffix("/review")
        .or_else(|| rest.strip_suffix("/plan"))
        .unwrap_or(rest);
    (1..=16).contains(&id.len())
        && !id.starts_with('0')
        && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// Serves the asset for the request path with the UI security headers.
#[cfg(test)]
pub(crate) fn serve(method: &Method, path: &str) -> Response {
    serve_conditional(method, path, &HeaderMap::new())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Identity,
    Gzip,
    NotAcceptable,
}

/// A quality is an integer in thousandths; malformed preferences are disabled.
fn quality(text: &str) -> u16 {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return 0;
    }
    match whole {
        "0" => fraction.parse::<u16>().unwrap_or(0) * 10_u16.pow(3 - fraction.len() as u32),
        "1" if fraction.bytes().all(|byte| byte == b'0') => 1000,
        _ => 0,
    }
}

fn preferred_encoding(headers: &HeaderMap) -> Encoding {
    let (mut gzip, mut identity, mut wildcard) = (None, None, None);
    for header in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = header.to_str() else {
            continue;
        };
        for token in value.split(',') {
            let mut parts = token.split(';');
            let name = parts.next().unwrap_or("").trim();
            let q = parts
                .find_map(|part| {
                    let part = part.trim();
                    let (name, value) = part.split_once('=').unwrap_or((part, ""));
                    name.trim()
                        .eq_ignore_ascii_case("q")
                        .then(|| quality(value.trim()))
                })
                .unwrap_or(1000);
            let slot = if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                &mut gzip
            } else if name.eq_ignore_ascii_case("identity") {
                &mut identity
            } else if name == "*" {
                &mut wildcard
            } else {
                continue;
            };
            *slot = Some(slot.unwrap_or(0).max(q));
        }
    }
    let gzip = gzip.or(wildcard).unwrap_or(0);
    let identity = identity.unwrap_or(if wildcard == Some(0) { 0 } else { 1000 });
    if gzip > 0 && gzip >= identity {
        Encoding::Gzip
    } else if identity > 0 {
        Encoding::Identity
    } else {
        Encoding::NotAcceptable
    }
}

/// True when an `If-None-Match` header names `tag` (or is `*`).
fn matches_etag(if_none_match: Option<&HeaderValue>, tag: &str) -> bool {
    let Some(value) = if_none_match.and_then(|value| value.to_str().ok()) else {
        return false;
    };
    value.split(',').map(str::trim).any(|candidate| {
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == tag
    })
}

/// Serves the asset like [`serve`], answering `304 Not Modified` when the
/// browser's cached copy (`If-None-Match`) is current. Pages reload from the
/// cache after one round trip per file instead of re-downloading the bundle.
pub(crate) fn serve_conditional(
    method: &Method,
    path: &str,
    request_headers: &HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let path = if is_page_route(path) { "/" } else { path };
    let Some(asset) = find(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let encoding = preferred_encoding(request_headers);
    let (body, tag) = match encoding {
        Encoding::Identity => (asset.body, asset.etag),
        Encoding::Gzip => (asset.gzip, asset.gzip_etag),
        Encoding::NotAcceptable => {
            let mut response = StatusCode::NOT_ACCEPTABLE.into_response();
            response
                .headers_mut()
                .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
            return response;
        }
    };
    let mut response = if matches_etag(request_headers.get(header::IF_NONE_MATCH), tag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else if method == Method::HEAD {
        StatusCode::OK.into_response()
    } else {
        body.into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::ETAG, HeaderValue::from_static(tag));
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if encoding == Encoding::Gzip {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if response.status() != StatusCode::NOT_MODIFIED {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    }
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(asset.content_type),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// Middleware in front of the API guard: UI paths answer here after the Host
/// check, every other path continues to the authenticated API unchanged.
pub(crate) async fn route(State(api): State<Api>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    if !is_ui_path(&path) {
        return next.run(req).await;
    }
    if !api.host_allowed(req.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = if path == LAUNCH_PATH {
        redeem(&api, req).await
    } else {
        serve_conditional(req.method(), &path, req.headers())
    };
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[derive(serde::Deserialize)]
struct LaunchRequest {
    code: String,
}

/// Exchanges a one-time launch code for the startup token.
///
/// Only a same-origin POST from the served page qualifies: the request must
/// carry the server's own Origin, so another site cannot redeem a code it
/// learned, and a wrong code consumes nothing.
async fn redeem(api: &Api, req: Request) -> Response {
    if req.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let own = api.own_origin();
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let same_origin = origins
        .next()
        .is_some_and(|origin| origin.as_bytes() == own.as_bytes())
        && origins.next().is_none();
    if !same_origin {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(body) = to_bytes(req.into_body(), LAUNCH_BODY_LIMIT).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(request) = serde_json::from_slice::<LaunchRequest>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(token) = api.0.launch.redeem(&request.code) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let mut response = axum::Json(serde_json::json!({ "token": token })).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_gzip_matches_the_optimized_assets_and_fits_the_budget() {
        use std::io::Read;
        let total: usize = ASSETS.iter().map(|asset| asset.gzip.len()).sum();
        assert!(total < 100_000, "embedded UI is {total} gzip bytes");
        for asset in ASSETS {
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(asset.gzip)
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, asset.body, "{}", asset.path);
        }
    }

    #[test]
    fn encoding_negotiation_honors_quality_exclusions_and_wildcards() {
        for (value, expected) in [
            ("", Encoding::Identity),
            ("br", Encoding::Identity),
            ("gzip", Encoding::Gzip),
            ("x-gzip", Encoding::Gzip),
            ("GZip;Q=1.000", Encoding::Gzip),
            ("gzip;q=0", Encoding::Identity),
            ("gzip;q=0,*;q=1", Encoding::Identity),
            ("gzip;q=0.5", Encoding::Identity),
            ("identity;q=0,gzip;q=0.5", Encoding::Gzip),
            ("identity;q=0.5,gzip;q=0.9", Encoding::Gzip),
            ("*;q=0", Encoding::NotAcceptable),
            ("*;q=0,gzip", Encoding::Gzip),
            ("identity;q=0", Encoding::NotAcceptable),
            ("gzip;q=wrong", Encoding::Identity),
            ("gzip;q", Encoding::Identity),
            ("gzip;q=1.1", Encoding::Identity),
            ("gzip;q=0.9999", Encoding::Identity),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(value));
            assert_eq!(preferred_encoding(&headers), expected, "{value}");
        }
        let mut repeated = HeaderMap::new();
        repeated.append(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity;q=0"),
        );
        repeated.append(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip;q=0.4"),
        );
        assert_eq!(preferred_encoding(&repeated), Encoding::Gzip);
    }

    #[tokio::test]
    async fn gzip_get_head_and_cache_validation_use_the_selected_representation() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        let asset = find("/ui/app.js").unwrap();
        let get = serve_conditional(&Method::GET, asset.path, &headers);
        assert_eq!(get.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(get.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(get.headers()[header::ETAG], asset.gzip_etag);
        assert_eq!(
            get.headers()[header::CONTENT_LENGTH],
            asset.gzip.len().to_string()
        );
        assert_eq!(
            to_bytes(get.into_body(), usize::MAX)
                .await
                .unwrap()
                .as_ref(),
            asset.gzip
        );
        let head = serve_conditional(&Method::HEAD, asset.path, &headers);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            asset.gzip.len().to_string()
        );
        assert_eq!(head.headers()[header::CONTENT_ENCODING], "gzip");
        assert!(
            to_bytes(head.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty()
        );
        // An identity validator cannot validate the distinct gzip bytes.
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static(asset.etag));
        assert_eq!(
            serve_conditional(&Method::GET, asset.path, &headers).status(),
            StatusCode::OK
        );
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static(asset.gzip_etag),
        );
        let cached = serve_conditional(&Method::GET, asset.path, &headers);
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[header::VARY], "Accept-Encoding");
        assert!(
            to_bytes(cached.into_body(), usize::MAX)
                .await
                .unwrap()
                .is_empty()
        );
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip;q=0,identity;q=0"),
        );
        let refused = serve_conditional(&Method::GET, asset.path, &headers);
        assert_eq!(refused.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!(refused.headers()[header::VARY], "Accept-Encoding");
    }

    #[test]
    fn every_asset_path_is_a_ui_path_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for asset in ASSETS {
            assert!(is_ui_path(asset.path), "{} outside UI prefix", asset.path);
            assert!(seen.insert(asset.path), "duplicate {}", asset.path);
            assert!(!asset.body.is_empty(), "{} is empty", asset.path);
        }
    }

    #[test]
    fn api_paths_are_never_ui_paths() {
        assert!(!is_ui_path("/api/experimental/v0/sessions"));
        assert!(!is_ui_path("/unknown"));
        assert!(!is_ui_path("/uix/app.js"));
    }

    #[test]
    fn session_deep_links_serve_the_page() {
        let index = find("/").unwrap().body;
        for path in [
            "/s/1",
            "/s/592",
            "/s/592/review",
            "/s/592/plan",
            "/settings",
            "/plans",
            "/plans/1",
        ] {
            assert!(is_ui_path(path), "{path}");
            let response = serve(&Method::GET, path);
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                find("/").unwrap().content_type,
                "{path}"
            );
            assert!(
                response
                    .headers()
                    .contains_key(header::CONTENT_SECURITY_POLICY)
            );
        }
        assert!(!index.is_empty());
        for path in [
            "/s/",
            "/s/0",
            "/s/01",
            "/s/x",
            "/s/1/",
            "/s/1/reviews",
            "/s/1/review/2",
            "/settings/",
            "/settings/providers",
            "/plans/",
            "/plans/0",
            "/plans/1/other",
            "/s/12345678901234567",
            "/s/../ui/app.js",
        ] {
            assert_eq!(
                serve(&Method::GET, path).status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
    }

    #[test]
    fn a_current_cached_copy_is_not_sent_again() {
        let first = serve(&Method::GET, "/ui/app.js");
        assert_eq!(first.status(), StatusCode::OK);
        let tag = first.headers()[header::ETAG].clone();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, tag.clone());
        let again = serve_conditional(&Method::GET, "/ui/app.js", &headers);
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(again.headers()[header::ETAG], tag);
        assert!(
            again
                .headers()
                .contains_key(header::CONTENT_SECURITY_POLICY)
        );
        let stale = HeaderValue::from_static("\"0000000000000000\"");
        headers.insert(header::IF_NONE_MATCH, stale);
        assert_eq!(
            serve_conditional(&Method::GET, "/ui/app.js", &headers).status(),
            StatusCode::OK
        );
        // Each file has its own validator.
        assert_ne!(
            serve(&Method::GET, "/ui/view.js").headers()[header::ETAG],
            tag
        );
    }

    #[test]
    fn unknown_ui_paths_and_traversal_are_not_found() {
        for path in ["/ui/", "/ui/../Cargo.toml", "/ui/missing.js", "/ui/app.js/"] {
            assert_eq!(serve(&Method::GET, path).status(), StatusCode::NOT_FOUND);
        }
        assert_eq!(
            serve(&Method::POST, "/").status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[test]
    fn index_ships_strict_security_headers_and_no_inline_script() {
        let response = serve(&Method::GET, "/");
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(!csp.contains("unsafe"));
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        let index = std::str::from_utf8(find("/").unwrap().body).unwrap();
        // Only the theme bootstrap runs before styles. Everything else is a
        // same-origin module; inline scripts remain forbidden by CSP.
        for chunk in index.split("<script").skip(1) {
            let tag = chunk.split('>').next().unwrap().trim();
            assert!(
                tag == "src=\"/ui/theme-init.js\"" || tag.starts_with("type=\"module\" src=\"/ui/")
            );
        }
    }

    #[test]
    fn index_preloads_every_module() {
        let index = std::str::from_utf8(find("/").unwrap().body).unwrap();
        for asset in ASSETS
            .iter()
            // The parser loads this classic script before the stylesheet;
            // modulepreload would fetch it again with a different script type.
            .filter(|a| {
                a.content_type == JS && a.path != "/ui/app.js" && a.path != "/ui/theme-init.js"
            })
        {
            let link = format!("<link rel=\"modulepreload\" href=\"{}\">", asset.path);
            assert!(
                index.contains(&link),
                "index.html does not preload {}",
                asset.path
            );
        }
    }

    #[test]
    fn generated_graph_covers_every_embedded_module() {
        assert_eq!(
            MODULE_IMPORTS.len(),
            ASSETS
                .iter()
                .filter(|asset| asset.content_type == JS)
                .count()
        );
        for (path, _) in MODULE_IMPORTS {
            assert_eq!(find(path).unwrap().content_type, JS);
        }
    }

    /// The module graph the page loads: every import of every embedded
    /// module, and every module `index.html` names, is served as
    /// JavaScript. A missing `ASSETS` entry loads a blank page in release.
    #[test]
    fn module_imports_resolve_to_embedded_assets() {
        let index = std::str::from_utf8(find("/").unwrap().body).unwrap();
        let mut entries: Vec<String> = index
            .split("src=\"")
            .chain(index.split("modulepreload\" href=\""))
            .skip(1)
            .filter_map(|chunk| chunk.split('"').next())
            .filter(|path| path.ends_with(".js"))
            .map(str::to_owned)
            .collect();
        for (from, imports) in MODULE_IMPORTS {
            for specifier in *imports {
                assert!(
                    specifier.starts_with("./"),
                    "{from} imports {specifier} outside the UI"
                );
                entries.push(format!("/ui/{}", &specifier[2..]));
            }
        }
        for path in entries {
            let response = serve(&Method::GET, &path);
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "module {path} is imported but not embedded in ASSETS"
            );
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                JS,
                "module {path} is not served as JavaScript"
            );
        }
    }

    /// A module on disk that no list mentions is a module someone forgot to
    /// embed.
    #[test]
    fn every_module_on_disk_is_embedded() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/ui/assets");
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.ends_with(".js") {
                let path = format!("/ui/{name}");
                assert!(find(&path).is_some(), "{name} is not embedded in ASSETS");
            }
        }
    }
}
