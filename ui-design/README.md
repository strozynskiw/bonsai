# ui-design

Design references for the bonsai web UI: one interface that supervises many
agents across projects. The work is planned, not built yet. Tracking: #237.

- **[SPEC.md](SPEC.md)** is the full specification: architecture (hub +
  workers), every view and its contents, data sources, behaviour, visual
  tokens, non-functional requirements, protocol gaps and phases.
- **[mockups/](mockups/)** holds the screen references. Each mockup comes
  as an editable source (`*.dc.html`) and a rendered `*.png`.

## Mockups

| Mockup | Screen | Status |
| --- | --- | --- |
| [c-mission-control](mockups/c-mission-control.png) | Mission control: start screen, agent board, approvals inbox | Target |
| [a2-console-calm](mockups/a2-console-calm.png) | Agent console: project tree, transcript, goal/todos/context/files | Target |
| [d2-review-comments](mockups/d2-review-comments.png) | Review with inline comments sent to agents as Ask or Fix | Target |
| [f-plan-canvas](mockups/f-plan-canvas.png) | Plan mode canvas: live plan document, findings, planner chat | Target |
| [e-mobile](mockups/e-mobile.png) | Phone: approve and steer a running goal | Target |
| [b-focus](mockups/b-focus.png) | Focus layout + ⌘K command palette | Variant of the console |
| [a-console](mockups/a-console.png) | Denser first console variant | Reference only |
| [d-review](mockups/d-review.png) | First review variant; reference for the completion report panel | Reference only |

The **Target** screens are the chosen direction. Where a mockup and
SPEC.md disagree, SPEC.md wins. Example content (sessions, costs, models)
is illustrative only.

## Viewing and editing

- **View a mockup interactively:** open any `mockups/*.dc.html` in a
  browser. `mockups/dc-lite.js` renders it, with no build or server
  needed. Fonts load from Google Fonts when online.
- **Re-render the PNGs after editing a source** (needs Google Chrome; set
  `CHROME=…` for another path):

  ```sh
  ui-design/mockups/render.sh
  ```

- **About the source format:** each source keeps its markup in `<x-dc>`,
  page styles in `<helmet>`, and its example data in `renderVals()`.
  `dc-lite.js` supports only what these files use: `{{path}}` holes,
  `<sc-for>` and `<sc-if>`.
