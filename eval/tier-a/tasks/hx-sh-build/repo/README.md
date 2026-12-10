# tiny-site

`sh build.sh` renders every `*.txt` page under `src/` into `build/`, keeping
the directory structure (for example `src/guides/install.txt` becomes
`build/guides/install.html`).

Builds are incremental. `tools/uptodate.sh` decides whether an output still
matches its source, `tools/compile.sh` renders one page, and `build/log`
records a `build <page>` or `skip <page>` line for every page.

Run `sh tests/smoke.sh` for a quick end-to-end check.
