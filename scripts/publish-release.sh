#!/usr/bin/env bash
# Copies one release from this (private) repository to the public yash-681/fileporter-releases, where the website and
# installed copies of FilePorter look. Run it after the tag's "Publish release" job has passed:
#
#   scripts/publish-release.sh v0.4.0            copy it and make it the latest version
#   scripts/publish-release.sh v0.2.0 --older    copy an old one without making it the latest
#
# Needs `gh`, signed in to an account that can write to the releases repository. The files stay byte for byte the same;
# only the addresses in latest.json change. Everything goes up as a draft first, so nobody ever sees half a release.
set -euo pipefail
FROM="${FROM:-yash-681/fileporter-backend}"
TO="${TO:-yash-681/fileporter-releases}"
SITE="https://fileporter.pages.dev"
tag="${1:?Which version? For example: scripts/publish-release.sh v0.4.0}"
latest=true; [[ "${2:-}" == "--older" ]] && latest=false

if gh release view "$tag" -R "$TO" >/dev/null 2>&1; then echo "$tag is already in $TO."; exit 1; fi
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir "$work/files"
gh release download "$tag" -R "$FROM" -D "$work/files"
if [[ -f "$work/files/latest.json" ]]; then
  sed "s#github.com/$FROM/#github.com/$TO/#g" "$work/files/latest.json" > "$work/latest.json"
  python3 - "$work/latest.json" "$tag" "$TO" "$work/files" <<'PY'
import json, os, sys
path, tag, repo, files = sys.argv[1:]
manifest = json.load(open(path))
assert manifest["version"] == tag.lstrip("v"), f"latest.json is for {manifest['version']}, not {tag}"
for name, p in manifest["platforms"].items():
    base, file = p["url"].rsplit("/", 1)
    assert base == f"https://github.com/{repo}/releases/download/{tag}", f"{name}: unexpected address {p['url']}"
    assert p["signature"] == open(os.path.join(files, file + ".sig")).read().strip(), f"{name}: signature differs"
PY
  mv "$work/latest.json" "$work/files/latest.json"
elif $latest; then echo "$tag has no latest.json, so installed copies couldn't update to it."; exit 1; fi
gh release view "$tag" -R "$FROM" --json body -q .body | sed "s#https://fileporter-website\.[a-z0-9-]*\.workers\.dev#$SITE#g; s#github.com/$FROM/releases#github.com/$TO/releases#g" > "$work/notes.md"
gh release create "$tag" "$work"/files/* -R "$TO" --title "FilePorter $tag" --notes-file "$work/notes.md" --draft >/dev/null
gh release edit "$tag" -R "$TO" --draft=false --latest=$latest >/dev/null
echo "$tag is public: https://github.com/$TO/releases/tag/$tag"
