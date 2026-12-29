#!/bin/sh
set -eu
exec python3 -IB "$TASK_DIR/check.py"
