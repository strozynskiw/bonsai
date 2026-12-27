# Live CSS appearance checks

`visual.cjs` compares an explicitly accepted stylesheet with the CSS served by
an isolated, built Bonsai app. It uses the same live DOM and browser for both
images, so fonts, operating system and runtime timestamps do not create a
cross-machine baseline mismatch. Production CSP stays enabled: comparison CSS
is served through an intercepted same-origin stylesheet URL.

The browser dependency is optional and is never part of building Bonsai.
Install it outside the checkout if it is not already available:

```sh
npm install --prefix /tmp/bonsai-visual playwright-core@1.66.0
```

Use a locally installed Chrome and start a fresh mock run. The accepted ref
must contain the design being preserved; `HEAD` works for an uncommitted CSS
cleanup. Baselines are required and are never accepted or updated implicitly.

```sh
.agents/skills/verifier-web/web.sh start --agents 3
BONSAI_PLAYWRIGHT_MODULE=/tmp/bonsai-visual/node_modules/playwright-core \
  node .agents/skills/verifier-web/checks/visual.cjs \
  --baseline-ref HEAD --output target/ui-visual/check
.agents/skills/verifier-web/web.sh stop
```

Use `--baseline-css /path/to/captured.css` instead of `--baseline-ref` for a
captured accepted stylesheet. `--run` selects another verifier-owned mock run
under `target/web-verification`. `--quick` limits the matrix to dark,
comfortable, phone and desktop cases. The full matrix has 308 comparisons:

- seven window sizes, including 320 px width and a 320 px high window;
- light/dark and comfortable/compact;
- empty chat, launch, settings, completed chat, context usage, run activity,
  unified Review, split Review (with its narrow-screen fallback), busy agents,
  board and timeline.

The chat and Review scenes use a real isolated mock-agent edit workflow and
answer its normal write prompts with Allow once. Busy-board metadata uses
controlled snapshots, including a queued agent and a waiting request; synthetic
sessions are never executed. No personal sessions, provider credentials or
browser profile are used. The launch link is read in memory and redacted from
errors, and the script writes no authentication state to its report.

Open `index.html` to choose a scene and switch Accepted / Current / Side by side.
Every pair also saves `*-before.png` and `*-after.png`. `report.json` records browser
version, stylesheet hashes, per-scene pixel/geometry/style results and errors.
The detector must notice a deliberate opacity change. It must also distinguish
automatic and fixed margins on a modal with identical geometry. Chrome can
return inconsistent pixel values for automatic margins on an open dialog after
a stylesheet change. The comparison uses the computed values for all four
modal margins and checks the rendered position and size separately.

A second baseline capture checks scene stability. Exact pixel matches pass;
otherwise at most 32 native-control raster edge pixels are allowed only when
all captured boxes, text, control values and drawn styles, including pseudo
styles, match. Larger differences or an unstable scene fail. Review the report
and images rather than increasing tolerance to accommodate an appearance change.

This is a CSS comparison against the current app's DOM, not a reconstruction
of the old app at the accepted ref. It cannot certify old/new JavaScript markup
or native shell behavior. Keep the source/compiled module checks and functional
browser checks alongside it. The script deliberately stays separate from
`run.sh`, so running the pure module suite needs no browser installation.

## Workspace interaction check

Run this on a separate fresh mock workspace. It exercises keyboard resizing,
the first message, model search, Mission Control, settings navigation,
saved plans, chat drafts, the context
drawer and confirmed single-session and project deletion. The test only
uses the verifier's loopback server and requires an empty history.

```sh
.agents/skills/verifier-web/web.sh start --agents 3
BONSAI_PLAYWRIGHT_MODULE=/tmp/bonsai-visual/node_modules/playwright-core \
  node .agents/skills/verifier-web/checks/workspace.cjs
.agents/skills/verifier-web/web.sh stop
```

Pass `--desktop` on a fresh run to load the desktop tree with a simulated
native bridge. It checks project routing, search and scroll restoration with
20 projects, duplicate folder names and 100 sessions in one peer project.

Add `--queue` to the workspace check to exercise ordinary follow-ups during a
slow turn, cancellation, navigation with a pending queue and interruption.

For response times use a separate fresh `web.sh start --release --agents 3`
run with the same Playwright module. Run `node .agents/skills/verifier-web/checks/latency.cjs`
then `web.sh stop`. Pass `--webkit` with Playwright WebKit installed to measure
the desktop browser engine. Compare the five samples on the same machine,
including the first cold start. Mock reply time excludes network provider latency.
