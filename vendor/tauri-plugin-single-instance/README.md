# Tauri single-instance plugin for Bonsai Desktop

Based on [tauri-plugin-single-instance 2.5.5](https://crates.io/crates/tauri-plugin-single-instance/2.5.5).
The upstream Linux dependency requires zbus 5, which is affected by
[RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724.html).
Use Tauri's Tokio runtime with zbus 6.10 or later on Linux. The service name,
method and arguments are unchanged so installed versions can still hand off
a folder during an update. The macOS and Windows implementations are unchanged.

Return to the published plugin once it supports a patched zbus version.
The upstream MIT and Apache 2.0 licenses are included.
