//! Authentication and workspace scoping shared by typed endpoint handlers.
use super::*;
use axum::{
    extract::{FromRequestParts, Path},
    http::request::Parts,
};

pub(super) struct ApiRequest {
    pub api: Api,
    pub id: Identity,
}

impl std::fmt::Debug for ApiRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiRequest")
            .field("workspace", &self.api.0.root)
            .field("request_id", &self.id.request)
            .finish_non_exhaustive()
    }
}

impl FromRequestParts<Api> for ApiRequest {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, api: &Api) -> Result<Self> {
        let id = parts
            .extensions
            .get::<Identity>()
            .cloned()
            .ok_or(Failure(StatusCode::UNAUTHORIZED, "unauthorized"))?;
        Ok(Self {
            api: api.clone(),
            id,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct SessionPath {
    pub session: String,
    pub inspection: Option<String>,
    pub image: Option<String>,
    pub output: Option<String>,
    pub artifact: Option<String>,
    pub interaction: Option<String>,
}

#[derive(Debug)]
pub(super) struct SessionRequest {
    pub request: ApiRequest,
    pub path: SessionPath,
    pub sid: SessionId,
    pub summary: crate::storage::SessionSummary,
}

impl FromRequestParts<Api> for SessionRequest {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, api: &Api) -> Result<Self> {
        let request = ApiRequest::from_request_parts(parts, api).await?;
        let Path(path) = Path::<SessionPath>::from_request_parts(parts, api)
            .await
            .map_err(|_| Failure(StatusCode::NOT_FOUND, "not_found"))?;
        let session = path
            .session
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
        let matched = parts
            .extensions
            .get::<axum::extract::MatchedPath>()
            .map(|p| p.as_str())
            .unwrap_or_default();
        let scope = if matched.contains("/artifacts") {
            "artifacts"
        } else if matched.contains("/interactions") {
            "respond"
        } else if parts.method == Method::GET {
            "read"
        } else {
            "control"
        };
        authorize(api, &request.id, scope, Some(session)).await?;
        let sid = SessionId::from_raw(session);
        // Scope from the small summary; only snapshot/export load the transcript.
        let summary = api
            .0
            .storage
            .session_summary(sid)
            .await
            .map_err(|_| Failure::internal())?
            .filter(|s| s.project_path == api.0.root)
            .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
        Ok(Self {
            request,
            path,
            sid,
            summary,
        })
    }
}

#[derive(Debug)]
pub(super) enum MutationKind {
    Control,
    #[cfg_attr(not(unix), allow(dead_code))]
    Checkpoint,
    Admission,
}

impl SessionRequest {
    pub async fn mutation(&self, kind: MutationKind) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let api = &self.request.api;
        let lock = api.0.mutations.clone().lock_owned().await;
        let scope = if self.path.interaction.is_some() {
            "respond"
        } else {
            "control"
        };
        authorize(api, &self.request.id, scope, Some(self.sid.as_i64())).await?;
        if !matches!(kind, MutationKind::Checkpoint) {
            reject_queued(api, self.sid).await?;
        }
        if matches!(kind, MutationKind::Admission) {
            refresh_policy(api).await?;
        }
        Ok(lock)
    }
}

#[derive(Debug, Deserialize)]
struct PlanPath {
    plan: String,
}

#[derive(Debug)]
pub(super) struct PlanRequest {
    pub request: ApiRequest,
    pub plan: crate::storage::SavedPlanId,
}

impl FromRequestParts<Api> for PlanRequest {
    type Rejection = Failure;
    async fn from_request_parts(parts: &mut Parts, api: &Api) -> Result<Self> {
        let request = ApiRequest::from_request_parts(parts, api).await?;
        let scope = if parts.method == Method::GET {
            "read"
        } else {
            "control"
        };
        authorize(api, &request.id, scope, None).await?;
        let Path(path) = Path::<PlanPath>::from_request_parts(parts, api)
            .await
            .map_err(|_| Failure(StatusCode::NOT_FOUND, "not_found"))?;
        let plan = path
            .plan
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
        Ok(Self {
            request,
            plan: crate::storage::SavedPlanId::from_raw(plan),
        })
    }
}

/// JSON checked without imposing a new Content-Type requirement on existing clients.
#[derive(Debug)]
pub(super) struct JsonBody<T>(pub T);

impl<S, T> axum::extract::FromRequest<S> for JsonBody<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = Failure;
    async fn from_request(req: Request, _state: &S) -> Result<Self> {
        let limit = request_body_limit(&req);
        let bytes = to_bytes(req.into_body(), limit)
            .await
            .map_err(|_| Failure(StatusCode::PAYLOAD_TOO_LARGE, "body_limit"))?;
        let axum::Json(value) = axum::Json::<T>::from_bytes(&bytes)
            .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_json"))?;
        Ok(Self(value))
    }
}
