#!/bin/sh
# Install beside the native Goose CLI (goose) and a local GGUF (model.gguf).
# Bonsai starts this script by absolute path in a disposable working directory.
set -eu
dir=${0%/*}
export GOOSE_PROVIDER=local
export GOOSE_MODEL="$dir/model.gguf"
export GOOSE_DISABLE_KEYRING=1
export GOOSE_MODE=approve
export GOOSE_LOCAL_ENABLE_THINKING=false
# Use the CPU. The macOS review sandbox does not grant Metal device access.
export GGML_METAL_DEVICES=0
exec "$dir/goose" acp
