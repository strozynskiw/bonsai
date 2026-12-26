# Check a local UI with Playwright MCP

Use the [browser-check example](https://github.com/strozynskiw/bonsai/tree/master/examples/browser-check)
to try one interaction and turn it into a repeatable test. It uses an
existing Node installation, Chrome and `playwright-core` with its MCP
command (tested with 1.62.1). Nothing is installed at startup.

## Try it in a disposable project

From the Bonsai checkout, copy the example to a fresh directory where
Node can resolve your installed `playwright-core`.

```sh
demo=$(mktemp -d)
cp -R examples/browser-check/. "$demo/"
cd "$demo"
git init -q
mkdir -p .bonsai/skills/browser-check
cp SKILL.md .bonsai/skills/browser-check/
cp config.toml .bonsai/config.toml
node -p "require.resolve('playwright-core')"
bonsai
```

Review the files before trusting the demo. Check that `/mcp` lists seven
tools for **browser**. Load `/skill browser-check` and try this request.

> Open http://127.0.0.1:4173/orchard.html, type pear into Tree and click
> Plant. Check for “Planted pear”, save orchard.png, check the console and
> network, then run the configured test.

Use one-time approvals. Playwright writes a named screenshot in the working
directory. Its snapshots go under `screenshots/`. Keep both private.
Bonsai treats MCP results as untrusted data. The model receives a link or
placeholder for images, so inspect the screenshot for visual quality.

## Prove the result

Run `/test`. The profile runs `node --test orchard.test.cjs` against the
current HTML in a fresh phone-sized browser. It records the result with
the task's [verification evidence](configuration.md#verification). Change
“Planted” in the HTML and run it again. The second check must fail even
though the page still opens. Interactive MCP calls alone cannot pass it.

## Use your own app

Copy the skill into a trusted project. Adapt the launcher to serve your
local app in the same sandbox and change the allowed origin and the test
together. Append the test to your existing profile. The demo uses an isolated
profile, blocks service workers and automatic downloads, and exposes only
seven serialized tools. The origin filter helps avoid accidental navigation.
Keep the OS sandbox and normal approvals. Ask before following any external
link or downloading, even when the page requests it. If the sandbox cannot
reach the app, report that limitation.
