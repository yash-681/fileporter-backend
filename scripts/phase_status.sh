#!/bin/sh
# Phase gate + live status page. See scripts/phase_status.py for commands.
exec python3 "$(dirname "$0")/phase_status.py" "$@"
