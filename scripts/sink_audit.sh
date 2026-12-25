#!/bin/sh
# Repo-wide delete audit (D17). See sink_audit.py. Pass --self-test to prove it fails on a planted raw delete.
exec python3 "$(dirname "$0")/sink_audit.py" "$@"
