//! The API's method/path table. Endpoint code never dispatches on path segments.
use super::extract::SessionRequest;
use super::*;

pub(super) fn router() -> Router<Api> {
    let router = Router::new()
        .route("/about", get(workspace::about).head(method_not_allowed))
        .route(
            "/whats-new",
            get(workspace::whats_new)
                .head(method_not_allowed)
                .post(workspace::take_whats_new),
        )
        .route(
            "/sessions",
            get(workspace::list_sessions)
                .head(method_not_allowed)
                .post(workspace::create_session)
                .delete(workspace::delete_history),
        )
        .route(
            "/sessions/search",
            get(workspace::search_sessions).head(method_not_allowed),
        )
        .route("/providers/test", post(providers::test_connection))
        .route("/models", get(workspace::models).head(method_not_allowed))
        .route(
            "/providers",
            get(providers::list)
                .head(method_not_allowed)
                .post(providers::connect),
        )
        .route(
            "/autonomy",
            get(policy::get).head(method_not_allowed).post(policy::set),
        )
        .route(
            "/history/cleanup",
            get(policy::get_cleanup)
                .head(method_not_allowed)
                .post(policy::set_cleanup),
        )
        .route(
            "/agents",
            get(library::agents::list)
                .head(method_not_allowed)
                .post(library::agents::change),
        )
        .route(
            "/skills",
            get(library::skills::list)
                .head(method_not_allowed)
                .post(library::skills::change),
        )
        .route(
            "/skills/{name}",
            get(library::skills::read).head(method_not_allowed),
        )
        .route(
            "/mcp",
            get(library::mcp::list)
                .head(method_not_allowed)
                .post(library::mcp::change),
        )
        .route("/plans", get(plans::list).head(method_not_allowed))
        .route("/plans/{plan}", get(plans::get).head(method_not_allowed))
        .route("/plans/{plan}/open", post(plans::open))
        .route(
            "/sessions/{session}",
            get(session_read::snapshot).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/autonomy",
            get(policy::get_session)
                .head(method_not_allowed)
                .post(policy::set_session),
        )
        .route(
            "/sessions/{session}/queue",
            post(queue::enqueue).delete(queue::cancel),
        )
        .route("/sessions/{session}/queue/release", post(queue::release))
        .route(
            "/sessions/{session}/inspections/{inspection}",
            get(session_read::inspection).head(method_not_allowed),
        )
        .route(
            "/mentions",
            get(session_read::workspace_mentions).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/mentions",
            get(session_read::mentions).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/worktree",
            get(worktree)
                .head(method_not_allowed)
                .post(session_mutations::land_worktree),
        )
        .route(
            "/sessions/{session}/worktree/conflicts",
            get(conflicts::read)
                .head(method_not_allowed)
                .post(conflicts::settle),
        )
        .route(
            "/sessions/{session}/checks",
            post(session_mutations::run_checks),
        )
        .route(
            "/sessions/{session}/finish",
            get(session_read::finish_preview)
                .head(method_not_allowed)
                .post(session_mutations::finish_commit),
        )
        .route(
            "/sessions/{session}/publish",
            get(session_read::publish_preview)
                .head(method_not_allowed)
                .post(session_mutations::publish),
        )
        .route(
            "/sessions/{session}/pull-request",
            get(session_read::pull_request).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/export",
            get(export_session).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/goal",
            get(session_read::goal)
                .head(method_not_allowed)
                .post(session_mutations::set_goal),
        )
        .route(
            "/sessions/{session}/events",
            get(events).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/artifacts",
            get(artifacts).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/artifacts/{artifact}",
            get(artifacts).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/images/{image}",
            get(session_read::image).head(method_not_allowed),
        )
        .route(
            "/sessions/{session}/outputs/{output}",
            get(session_read::saved_output).head(method_not_allowed),
        )
        .route("/sessions/{session}/messages", post(send_message))
        .route(
            "/sessions/{session}/model",
            post(session_mutations::set_model),
        )
        .route(
            "/sessions/{session}/context",
            get(context::get)
                .head(method_not_allowed)
                .post(context::edit),
        )
        .route(
            "/sessions/{session}/mode",
            post(session_mutations::set_mode),
        )
        .route(
            "/sessions/{session}/work-mode",
            post(session_mutations::set_work_mode),
        )
        .route("/sessions/{session}/ask", post(session_mutations::ask))
        .route("/sessions/{session}/title", post(session_mutations::rename))
        .route(
            "/sessions/{session}/plan/tasks",
            post(session_mutations::set_task_status),
        )
        .route(
            "/sessions/{session}/review/questions",
            post(review_questions),
        )
        .route("/sessions/{session}/review/fixes", post(review_fixes))
        .route(
            "/sessions/{session}/plan/comments",
            post(session_mutations::comment_plan),
        )
        .route(
            "/sessions/{session}/plan/split",
            post(session_mutations::split_goal),
        )
        .route(
            "/sessions/{session}/plan/save",
            post(session_mutations::save_plan),
        )
        .route(
            "/sessions/{session}/start",
            post(session_mutations::start_plan),
        )
        .route("/sessions/{session}/resume", post(resume))
        .route("/sessions/{session}/interrupt", post(interrupt))
        .route(
            "/sessions/{session}/interactions/{interaction}/responses",
            post(session_mutations::respond),
        );
    let router = router
        .route(
            "/sessions/{session}/checkpoints",
            get(session_read::checkpoints).head(method_not_allowed),
        )
        .route("/sessions/{session}/fork", post(session_mutations::fork))
        .route(
            "/sessions/{session}/rewind",
            post(session_mutations::rewind),
        );
    Router::new()
        .nest(PREFIX, router)
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
}

async fn not_found() -> Failure {
    Failure(StatusCode::NOT_FOUND, "not_found")
}

async fn method_not_allowed() -> Failure {
    Failure(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
}

async fn worktree(context: SessionRequest) -> Result<Response> {
    worktree_preview(&context.request.api, context.sid).await
}
async fn export_session(context: SessionRequest, req: Request) -> Result<Response> {
    export(
        &context.request.api,
        context.sid,
        &context.summary,
        req.uri().query(),
    )
    .await
}
async fn events(context: SessionRequest, headers: HeaderMap) -> Result<Response> {
    stream(
        &context.request.api,
        &context.request.id,
        context.sid,
        &headers,
    )
    .await
}
async fn artifacts(context: SessionRequest) -> Result<Response> {
    artifact(
        &context.request.api,
        &context.request.id,
        context.sid.as_i64(),
        context.path.artifact.as_deref(),
    )
    .await
}
async fn send_message(context: SessionRequest, req: Request) -> Result<Response> {
    message(&context.request.api, &context.request.id, context.sid, req).await
}

async fn resume(context: SessionRequest, req: Request) -> Result<Response> {
    session_mutations::resume_or_interrupt(context, req, "resume").await
}
async fn interrupt(context: SessionRequest, req: Request) -> Result<Response> {
    session_mutations::resume_or_interrupt(context, req, "interrupt").await
}
async fn review_questions(context: SessionRequest, req: Request) -> Result<Response> {
    session_mutations::review(context, req, "questions").await
}
async fn review_fixes(context: SessionRequest, req: Request) -> Result<Response> {
    session_mutations::review(context, req, "fixes").await
}
