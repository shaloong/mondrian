#!/usr/bin/env bash
set -eu
exec python3 "$(dirname "$0")/arch_metrics.py" "$@"
