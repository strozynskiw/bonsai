#!/usr/bin/env python3
"""Exercise Cargo's actual asset compiler against disposable source trees."""
import gzip
import os
import random
import string
import subprocess
import sys
import tempfile
from pathlib import Path

compiler = str(Path(sys.argv[1]).resolve())


def build(files, expected=None):
    with tempfile.TemporaryDirectory(prefix="bonsai-ui-build-") as temporary:
        root = Path(temporary)
        assets = root / "src/server/ui/assets"
        assets.mkdir(parents=True)
        for name, content in files.items():
            (assets / name).write_text(content)
        output = root / "out"
        output.mkdir()
        result = subprocess.run([compiler], env={**os.environ, "CARGO_MANIFEST_DIR": str(root), "OUT_DIR": str(output)}, capture_output=True, text=True, timeout=30)
        if expected is not None:
            assert result.returncode != 0, f"Compiler accepted {expected}"
            assert expected in result.stderr, result.stderr
            return
        assert result.returncode == 0, result.stderr
        generated = {path.name: path.read_bytes() for path in (output / "ui").iterdir()}
        for name, content in generated.items():
            if name.endswith(".gz"):
                assert gzip.decompress(content) == generated[name[:-3]]
        return generated, (output / "ui-assets.rs").read_bytes()


base = {
    "index.html": '<script type="module" src="/ui/app.js"></script>',
    "style.css": 'body { color: green }',
    "app.js": '''import { sample } from './peer.js';
import './peer.js';
export { sample } from './peer.js';
export * from './peer.js';
export async function inspect() { return import('./peer.js'); }
export async function inspectTemplate() { return import(`./peer.js`); }
export const text = "import './missing.js'";
export class Probe { #value = sample; read() { return this.#value; } }
''',
    "peer.js": 'export const sample = "<script>inert</script>";',
}
first = build(base)
assert first == build(base), "Identical inputs must produce identical assets, gzip and validators"
assert b'./peer.js' not in first[0]['app.js']
assert 'peer.js.gz' not in first[0] and b'/ui/peer.js' not in first[1]
# Exercise the actual linked module without a filesystem to resolve imports.
subprocess.run(["node", "--input-type=module", "-e", """
import { readFileSync } from 'node:fs';
const { inspect, Probe, inspectTemplate } = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
if ((await inspect()).sample !== new Probe().read() ||
    (await inspectTemplate()).sample !== "<script>inert</script>") throw Error("unlinked import");
"""], input=first[0]["app.js"], check=True, timeout=10)
assert b'./missing.js' in first[0]['app.js'], "Strings that resemble imports must stay strings"
# The standalone module retains its test API. Linking can drop the unused
# export, but must keep side effects even when their return value is unused.
linked, _ = build({**base, "app.js": """
import './peer.js';
globalThis.fire();
if (globalThis.events.join() !== "init,click") throw Error("missing callback");
""", "peer.js": """
export function testOnly() { return "test-only-marker"; }
globalThis.events = [];
const unused = globalThis.events.push("init");
globalThis.fire = () => globalThis.events.push("click");
"""})
assert b"test-only-marker" in linked["peer.js"]
assert b"test-only-marker" not in linked["app.js"]
subprocess.run(["node", "--input-type=module"], input=linked["app.js"], check=True, timeout=10)
# Trim between rules and before ordinary values. Keep selectors, custom properties and strings intact.
css = """/*! license */
/* top level
   explanation */
.a/**/.b { content: "/* literal */"; --theme: /**/ green; }
@media screen { .c { color: red } }
""".replace("\n", "\r\n")
compiled = build({**base, "style.css": css})[0]["style.css"].decode()
assert compiled == ('/*! license */.a/**/.b{content:"/* literal */";--theme: /**/ green}'
                    '@media screen{.c{color:red }}')
nested = """@container (width > 20px) {
  .a .b:hover,
  .c .d {
    --tokens: { one; two } three, four;
    --empty: ;
    color: var(--theme);
    padding: calc(2px + 3px);
    content: "; }";
    background: url("data:text/plain; hello");
  }
}
"""
assert build({**base, "style.css": nested})[0]["style.css"].decode() == (
    '@container (width > 20px){.a .b:hover,.c .d{--tokens: { one; two } three, four;--empty: ;color:var(--theme);'
    'padding:calc(2px + 3px);content:"; }";background:url("data:text/plain; hello")}}'
)
# Only quotes and spaces that mean nothing go. Properties move next to their
# family, and those that override one another keep their order.
packed = '''.a [data-level="high"] .b, .a [data-level="75%"] { color: rgb(1, 2, 3); margin: 0 auto; border: 0; margin-top: 1px; }
.c:is(.d, .e) .f { transition: color .1s, margin .2s; }
'''
assert build({**base, "style.css": packed})[0]["style.css"].decode() == (
    '.a [data-level=high] .b,.a [data-level="75%"]{border:0;color:rgb(1,2,3);margin:0 auto;margin-top:1px}'
    '.c:is(.d,.e) .f{transition:color .1s,margin .2s}'
)
# Only private design tokens may be shortened. Preserve script references,
# literal text, similarly named tokens, fallbacks and existing short names.
theme = '''
:root { --A: red; --accent: green; --accent-alt: blue; --surface-active: white; }
.a { color: var(--accent); background: var(--surface-active, var(--A)); }
.b { color: var(--accent-alt); background: var(--surface-active); }
.c { content: "var(--surface-active)"; background: var(--surface-active); }
'''
page = build({**base, "style.css": theme, "app.js": base["app.js"] + 'globalThis.name = "var(--accent)";'})[0]
sheet = page["style.css"].decode()
assert '--A: red' in sheet and 'var(--A)' in sheet
assert '--accent: green' in sheet and 'var(--accent)' in sheet
assert '--accent-alt: blue' in sheet and 'var(--accent-alt)' in sheet
assert sheet.count('--surface-active') == 1 and '"var(--surface-active)"' in sheet
short_name = sheet.split(': white')[0].split(';')[-1]
assert short_name != '--A' and sheet.count('var(' + short_name) == 3, sheet
# Long browser names are read through one constant each, also after `?.`.
names = build({"index.html": base["index.html"], "style.css": base["style.css"], "app.js": '''
const node = { textContent: "a", setAttribute(name, value) { this[name] = `${value}`; } }, none = null;
node.setAttribute("open", String(1 > 2));
if (node.textContent + node.open + none?.textContent !== "afalseundefined") throw Error("renamed property");
'''})
subprocess.run(["node", "--input-type=module"], input=names[0]["app.js"], check=True, timeout=10)
# An alias must not shadow a real global of the same name. Computed and
# optional accesses must retain the receiver and short-circuit as before.
short = build({"index.html": base["index.html"], "style.css": base["style.css"], "app.js": """
const box = { values: [], append(value) { this.values.push(value); } };
globalThis.$_a = "real"; globalThis.$a = "!";
box.append($_a + $a);
const missing = box.absent;
if (box.values.length !== 1 || box.values[0] !== "real!" || missing?.append(0)) throw Error("alias collision");
"""})
subprocess.run(["node", "--input-type=module"], input=short[0]["app.js"], check=True, timeout=10)
# Repeated DOM arguments can share a constant. Keep a real global with
# the same short name, tagged templates, receiver and evaluation order.
arguments = build({"index.html": base["index.html"], "style.css": base["style.css"], "app.js": """
globalThis.$0 = "global";
const calls = [];
const receiver = { record(key, value) { calls.push([this === receiver, key, value]); } };
function tag(parts) { return parts.raw[0] + "!"; }
for (const n of [1, 2]) {
    receiver.record("aria-label", `row ${n}`);
    receiver.record(`aria-label`, tag`aria-label`);
    receiver?.record("aria-label", $0);
    receiver.absent?.("aria-label", calls.pop());
}
receiver.record('aria-label', '"span"');
if (calls.length !== 7 || calls.some(([same, name]) => !same || name !== 'aria-label') ||
    calls.map(call => call[2]).join('|') !== 'row 1|aria-label!|global|row 2|aria-label!|global|"span"') {
  throw Error("changed arguments");
}
"""})[0]["app.js"]
subprocess.run(["node", "--input-type=module"], input=arguments, check=True, timeout=10)
# Global calls are observable. The string behind the tagged template
# must remain a raw template, even when both plain uses are shared.
checks = 'check("aria-label", input.value === "aria-label", tag`aria-label`);' * 24
repeated = build({"index.html": base["index.html"], "style.css": base["style.css"],
                  "app.js": """
globalThis.$0 = 'real';
let reads = 0;
const input = { get value() { ++reads; return "aria-" + "label"; } };
function tag(parts) { return parts.raw[0]; }
globalThis.check = (name, same, raw) => {
  if (!same || name !== raw || $0 !== "real") throw Error("changed literal or captured global");
};
""" + checks + 'if (reads !== 24) throw Error("lost getter");'})[0]["app.js"]
subprocess.run(["node", "--input-type=module"], input=repeated, check=True, timeout=10)
# 24 tagged templates, one shared name and the getter return value at most.
assert repeated.count(b'aria-label') <= 26, "repeated literal arguments still in the linked script"
# A discarded value can still invoke a getter. Keep WebView and browser
# global reads observable through the compression pass.
probe = build({"index.html": base["index.html"], "style.css": base["style.css"], "app.js": """
Object.defineProperty(globalThis, "probe", {
  get() { calls.push("global"); return { get value() { calls.push("property"); } }; }
});
const calls = [];
probe.value;
if (calls.join() !== "global,property") throw Error("getter side effects lost");
"""})
subprocess.run(["node", "--input-type=module"], input=probe[0]["app.js"], check=True, timeout=10)
build({**base, "app.js": "import './missing.js';"}, "imports missing JavaScript asset")
build({**base, "app.js": "import '../outside.js';"}, "outside the UI")
build({**base, "app.js": "export const broken = ;"}, "JavaScript parse errors")
build({**base, "app.js": "export function load(name) { return import(name); }"}, "must name a literal module")
build({**base, "app.js": "export function load(name) { return import(`./${name}.js`); }"}, "must name a literal module")
build({**base, "forgotten.js": "export const missing = true"}, "Unreachable UI module")
build({**base, "theme-init.js": "import './peer.js'"}, "Theme bootstrap cannot import")
build({**base, "peer.js": "export const other = 1"}, "Link UI modules")
build({name: content for name, content in base.items() if name != "index.html"}, "Missing required UI asset index.html")
rng = random.Random(0)
payload = ''.join(rng.choices(string.ascii_letters + string.digits, k=240_000))
build({"index.html": base["index.html"], "style.css": base["style.css"], "app.js": f'export const payload = "{payload}";'}, "budget is below")
print('ok   build-assets (determinism, import shapes, invalid input and size limit)')
