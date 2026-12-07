//! Built-in browser UI for `bonsai serve`: static assets embedded in the
//! binary. The assets hold no secrets and are served without a bearer token,
//! behind the same Host policy as the API. Everything the page does goes
//! through the authenticated API; this module grants no authority.
pub(crate) mod launch;

use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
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
}

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const SVG: &str = "image/svg+xml";

/// Every servable path. Anything else under the UI prefix is a 404; there is
/// no filesystem lookup, so no traversal surface.
pub(crate) const ASSETS: &[Asset] = &[
    Asset {
        path: "/",
        content_type: HTML,
        body: include_bytes!("assets/index.html"),
    },
    Asset {
        path: "/ui/style.css",
        content_type: CSS,
        body: include_bytes!("assets/style.css"),
    },
    Asset {
        path: "/ui/favicon.svg",
        content_type: SVG,
        body: include_bytes!("assets/favicon.svg"),
    },
    Asset {
        path: "/ui/app.js",
        content_type: JS,
        body: include_bytes!("assets/app.js"),
    },
    Asset {
        path: "/ui/api.js",
        content_type: JS,
        body: include_bytes!("assets/api.js"),
    },
    Asset {
        path: "/ui/sse.js",
        content_type: JS,
        body: include_bytes!("assets/sse.js"),
    },
    Asset {
        path: "/ui/store.js",
        content_type: JS,
        body: include_bytes!("assets/store.js"),
    },
    Asset {
        path: "/ui/view.js",
        content_type: JS,
        body: include_bytes!("assets/view.js"),
    },
    Asset {
        path: "/ui/chat.js",
        content_type: JS,
        body: include_bytes!("assets/chat.js"),
    },
    Asset {
        path: "/ui/markdown.js",
        content_type: JS,
        body: include_bytes!("assets/markdown.js"),
    },
    Asset {
        path: "/ui/review.js",
        content_type: JS,
        body: include_bytes!("assets/review.js"),
    },
    Asset {
        path: "/ui/plan.js",
        content_type: JS,
        body: include_bytes!("assets/plan.js"),
    },
    Asset {
        path: "/ui/plan-selection.js",
        content_type: JS,
        body: include_bytes!("assets/plan-selection.js"),
    },
    Asset {
        path: "/ui/plan-graph.js",
        content_type: JS,
        body: include_bytes!("assets/plan-graph.js"),
    },
    Asset {
        path: "/ui/settings.js",
        content_type: JS,
        body: include_bytes!("assets/settings.js"),
    },
    Asset {
        path: "/ui/plans.js",
        content_type: JS,
        body: include_bytes!("assets/plans.js"),
    },
    Asset {
        path: "/ui/palette.js",
        content_type: JS,
        body: include_bytes!("assets/palette.js"),
    },
    Asset {
        path: "/ui/route.js",
        content_type: JS,
        body: include_bytes!("assets/route.js"),
    },
    Asset {
        path: "/ui/mission.js",
        content_type: JS,
        body: include_bytes!("assets/mission.js"),
    },
    Asset {
        path: "/ui/notify.js",
        content_type: JS,
        body: include_bytes!("assets/notify.js"),
    },
    Asset {
        path: "/ui/inbox.js",
        content_type: JS,
        body: include_bytes!("assets/inbox.js"),
    },
    Asset {
        path: "/ui/models.js",
        content_type: JS,
        body: include_bytes!("assets/models.js"),
    },
];

/// Strict policy: own-origin scripts, styles and API calls only. No inline
/// script, no framing, no form posts, no plugin content.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
                   img-src 'self' data:; connect-src 'self'; font-src 'self'; \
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
    serve_conditional(method, path, None)
}

/// Strong validator for an embedded body: FNV-1a over its bytes. Assets are
/// compiled in, so the tag changes exactly when a build changes the file.
fn etag(body: &[u8]) -> String {
    let hash = body.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("\"{hash:016x}\"")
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
    if_none_match: Option<&HeaderValue>,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let path = if is_page_route(path) { "/" } else { path };
    let Some(asset) = find(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let tag = etag(asset.body);
    let mut response = if matches_etag(if_none_match, &tag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else if method == Method::HEAD {
        StatusCode::OK.into_response()
    } else {
        asset.body.into_response()
    };
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&tag) {
        headers.insert(header::ETAG, value);
    }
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
        serve_conditional(
            req.method(),
            &path,
            req.headers().get(header::IF_NONE_MATCH),
        )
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
        let again = serve_conditional(&Method::GET, "/ui/app.js", Some(&tag));
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(again.headers()[header::ETAG], tag);
        assert!(
            again
                .headers()
                .contains_key(header::CONTENT_SECURITY_POLICY)
        );
        let stale = HeaderValue::from_static("\"0000000000000000\"");
        assert_eq!(
            serve_conditional(&Method::GET, "/ui/app.js", Some(&stale)).status(),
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
        // Every <script> must load a same-origin module; CSP would block inline.
        for chunk in index.split("<script").skip(1) {
            assert!(chunk.trim_start().starts_with("type=\"module\" src=\"/ui/"));
        }
    }

    #[test]
    fn index_preloads_every_module() {
        let index = std::str::from_utf8(find("/").unwrap().body).unwrap();
        for asset in ASSETS
            .iter()
            .filter(|a| a.content_type == JS && a.path != "/ui/app.js")
        {
            let link = format!("<link rel=\"modulepreload\" href=\"{}\">", asset.path);
            assert!(
                index.contains(&link),
                "index.html does not preload {}",
                asset.path
            );
        }
    }

    /// Relative module specifiers in `text`: static (`… from './x.js'`,
    /// multi-line or not), side-effect (`import './x.js'`) and dynamic
    /// (`import('./x.js')`).
    fn relative_imports(text: &str) -> Vec<&str> {
        let mut found = Vec::new();
        for prefix in ["from ", "import ", "import("] {
            for (at, _) in text.match_indices(prefix) {
                let rest = &text[at + prefix.len()..];
                let Some(quote) = rest.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
                    continue;
                };
                let rest = &rest[1..];
                let Some(end) = rest.find(quote) else {
                    continue;
                };
                let specifier = &rest[..end];
                if specifier.starts_with("./") || specifier.starts_with("../") {
                    found.push(specifier);
                }
            }
        }
        found
    }

    #[test]
    fn relative_imports_cover_every_import_shape() {
        let text = "import { a,\n  b } from './one.js';\nimport './two.js';\nconst m = await import(\"./three.js\");\nconst s = 'from here';";
        assert_eq!(
            relative_imports(text),
            vec!["./one.js", "./two.js", "./three.js"]
        );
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
        for asset in ASSETS.iter().filter(|a| a.content_type == JS) {
            let text = std::str::from_utf8(asset.body).unwrap();
            for specifier in relative_imports(text) {
                assert!(
                    specifier.starts_with("./"),
                    "{} imports {specifier} outside the UI",
                    asset.path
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
