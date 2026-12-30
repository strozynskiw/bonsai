use super::common::{ModalCaches, ModalLines, ModalScrollView};
use super::*;

/// The subtitle every sandbox popup carries.
const SANDBOX_SUBTITLE: &str = "Toggles save preferences. Use --temporary until exit.";
/// What the file-system toggle does.
const SANDBOX_DESC: &str =
    "OS kernel blocks writes outside the paths below, independent of approvals.";
/// Explain the selected setting without promising unavailable exceptions.
fn network_description(
    sandbox: &crate::sandbox::CommandSandbox,
    level: crate::tool::ApprovalLevel,
) -> &'static str {
    if !sandbox.is_active() {
        "Network limits need an active sandbox. Approval rules still apply."
    } else if !sandbox.deny_network() {
        "Command and domain approval rules still apply."
    } else if !sandbox.process_network_denied() {
        if sandbox.backend().blocks_tcp() {
            "Other command traffic can still pass."
        } else {
            "This backend cannot block command traffic."
        }
    } else if sandbox.network_mode() == crate::sandbox::NetworkMode::Deny {
        "Public network requests need approval."
    } else if !sandbox.auto_https_enabled() {
        "Automatic HTTPS reads are unavailable here."
    } else if !sandbox.bash_level(level).prefers_sandbox_variants() {
        "Automatic public reads require auto-accept or yolo."
    } else {
        "Selected public reads can run automatically in a trusted foreground session."
    }
}

pub(super) fn render_sandbox_status(f: &mut Frame, area: Rect, app: &AppState, cursor: usize) {
    let Some((header, body, footer)) = sandbox_lines(app, cursor) else {
        render_modal_notice(f, area, "Sandbox", "Sandbox state is unavailable.");
        return;
    };
    // A scrollable body, not a windowed one: the writable-root list can outgrow the
    // popup, and a list the user cannot reach is worse than a scrollbar.
    render_scrollable_modal(
        f,
        area,
        "Sandbox",
        ModalLines {
            header: &header,
            body: &body,
            footer: &footer,
        },
        ModalScrollView {
            scroll: app.modal_ui.modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

/// Header, body and footer of the sandbox popup, built once so the renderer, the
/// height it asks for and the scroll clamp all resolve the same lines. `None` when
/// the session has no sandbox state to describe.
pub(super) fn sandbox_lines(
    app: &AppState,
    cursor: usize,
) -> Option<(Vec<Line<'static>>, Vec<Line<'static>>, Vec<Line<'static>>)> {
    let sandbox = app.sandbox.as_ref()?;
    let p = theme::palette();
    let backend_available = sandbox.backend().is_available();
    let is_enabled = sandbox.is_enabled();
    let deny_network = sandbox.deny_network();
    let policy = sandbox.policy();

    let backend_style = if backend_available {
        theme::body(p.success)
    } else {
        theme::dim()
    };
    let header = vec![
        modal_subtitle(SANDBOX_SUBTITLE),
        Line::from(vec![
            Span::styled("Backend  ", theme::muted()),
            Span::styled(sandbox.backend().label(), backend_style),
        ]),
    ];

    let mut body = vec![
        row_value_line(
            cursor == 0,
            "Sandbox ",
            if is_enabled { "on " } else { "off" },
            if is_enabled { p.success } else { p.muted },
            (!backend_available && is_enabled).then_some("no backend"),
        ),
        row_value_line(
            cursor == 1,
            "Network ",
            sandbox.network_mode().label(),
            if deny_network { p.error } else { p.success },
            if deny_network && sandbox.is_active() {
                sandbox.backend().network_gap()
            } else {
                None
            },
        ),
    ];
    body.extend(
        sandbox
            .network_summary()
            .split(" · ")
            .map(sandbox_description),
    );
    body.extend([
        sandbox_description(if cursor != 0 {
            network_description(sandbox, app.modes.approval_level)
        } else if sandbox.is_active() {
            SANDBOX_DESC
        } else {
            "The sandbox does not limit writes."
        }),
        Line::from(""),
        section_header("Writable paths"),
    ]);
    for root in &policy.writable_roots {
        body.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(root.display().to_string(), theme::dim()),
        ]));
    }

    let footer = vec![footer_hint_line(SANDBOX_HINTS)];
    Some((header, body, footer))
}

/// Rows the sandbox popup asks for: the chrome, both toggles with their
/// descriptions and the writable-paths heading, plus one root. The measurement
/// uses the widest wording each row can carry, and further roots scroll — so the
/// heading and its first entry are always on screen and nothing is unreachable.
pub(super) fn sandbox_status_rows(area: Rect) -> u16 {
    let inner_width = ModalFootprint::Prompt
        .width(area)
        .saturating_sub(MODAL_FRAME_COLUMNS);
    let width = inner_width.max(1) as usize;
    let palette = theme::palette();
    let header = vec![
        modal_subtitle(SANDBOX_SUBTITLE),
        Line::from(vec![
            Span::styled("Backend  ", theme::muted()),
            Span::styled("macos seatbelt", theme::dim()),
        ]),
    ];
    let body = vec![
        row_value_line(false, "Sandbox ", "off ", palette.muted, Some("no backend")),
        row_value_line(
            false,
            "Network ",
            "allow",
            palette.error,
            Some("unenforced"),
        ),
        sandbox_description("commands offline"),
        sandbox_description("web tools blocked"),
        sandbox_description("Bonsai can handle eligible localhost and selected HTTPS reads"),
        sandbox_description(
            "Selected public reads can run automatically in a trusted foreground session.",
        ),
        Line::from(""),
        section_header("Writable paths"),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("/tmp/project-roots", theme::dim()),
        ]),
    ];
    shell_modal_rows(
        wrapped_lines_height(&header, width) as u16,
        wrapped_lines_height(&body, width) as u16,
        1,
    )
}

/// The dim explanation indented under a toggle.
fn sandbox_description(text: &'static str) -> Line<'static> {
    Line::from(vec![Span::raw("    "), Span::styled(text, theme::dim())])
}
