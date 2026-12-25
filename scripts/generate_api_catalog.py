#!/usr/bin/env python3
"""Generate the display-only OpenAPI catalog from registered Tauri commands."""

import argparse
import json
import re
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
HANDLERS = ROOT / "src-tauri/src/lib.rs"
CONTRACTS = ROOT / "docs/contracts"
ROADMAP = ROOT / "docs/mole-integration.html"
OUTPUT = ROOT / "api/openapi.json"

TAGS = {
    "app": "App & settings",
    "files": "Files & scanning",
    "organize": "Organize",
    "sharing": "Devices & transfers",
    "assist": "Assistant & previews",
}

PLANNED = []


def command_handlers() -> list[tuple[str, str]]:
    source = HANDLERS.read_text(encoding="utf-8")
    block = source.split("macro_rules! with_commands", 1)[1].split(
        "macro_rules! handler_list", 1
    )[0]
    return re.findall(r"\b([a-z]+)::([a-z][a-z0-9_]*)\b", block)


def contract_rows(
    registered: set[str],
) -> dict[str, tuple[str, str, str, str, str]]:
    rows: dict[str, tuple[str, str, str, str, str]] = {}
    for path in sorted(CONTRACTS.rglob("*.md")):
        text = path.read_text(encoding="utf-8")
        for line in text.splitlines():
            if "|" not in line or "`" not in line:
                continue
            cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
            if len(cells) < 3:
                continue
            for name in re.findall(r"`([a-z][a-z0-9_]*)`", cells[0]):
                if name in registered:
                    rows[name] = (
                        cells[1],
                        cells[2],
                        cells[3] if len(cells) > 4 else "See command contract.",
                        cells[-1],
                        str(path.relative_to(ROOT)),
                    )
    return rows


def type_name(cell: str) -> str | None:
    match = re.search(r"`([A-Z][A-Za-z0-9_<>, \[\]|?]*)`", cell)
    if not match:
        return None
    name = re.match(r"[A-Z][A-Za-z0-9_]*", match.group(1))
    return name.group(0) if name else None


def clean_cell(cell: str) -> str:
    return re.sub(r"`([^`]*)`", r"\1", cell).replace("<br>", " ").strip()


def contract_version() -> str:
    readme = (CONTRACTS / "README.md").read_text(encoding="utf-8")
    match = re.search(r"Contract version:\s*([0-9.]+)", readme)
    if not match:
        raise ValueError("could not read the contract version from docs/contracts/README.md")
    return match.group(1)


def operation(
    name: str,
    tag: str,
    status: str,
    summary: str,
    description: str,
    request_type: str | None = None,
    response_type: str | None = None,
    contract_path: str | None = None,
) -> dict:
    details = [
        "Transport: Tauri IPC (`invoke`), not HTTP.",
        description,
    ]
    if request_type:
        details.append(
            f"Request DTO: [`{request_type}`](../bindings/{request_type}.ts)."
        )
    if response_type:
        details.append(
            f"Response DTO: [`{response_type}`](../bindings/{response_type}.ts)."
        )
    if contract_path:
        details.append(f"Contract: [`{contract_path}`](../{contract_path}).")
    details.append("This catalog is display-only; this operation cannot be called from Swagger UI.")

    result = {
        "tags": [tag],
        "summary": f"[{status.replace('-', ' ').title()}] {summary}",
        "description": "\n\n".join(details),
        "operationId": name,
        "x-fileporter-status": status,
        "x-fileporter-transport": "tauri-ipc",
        "x-fileporter-request-type": request_type,
        "x-fileporter-response-type": response_type,
        "x-fileporter-contract": contract_path,
        "responses": {
            "200": {
                "description": (
                    f"Tauri IPC result: {response_type or 'see contract'}. "
                    "This is not an HTTP response."
                )
            },
            "default": {
                "description": "Tauri AppError rejection; see docs/contracts/errors.md."
            },
        },
    }
    if request_type:
        result["requestBody"] = {
            "required": True,
            "description": (
                f"Tauri invoke argument `req`, typed as `{request_type}`. "
                "See the generated binding linked below."
            ),
            "content": {
                "application/json": {
                    "schema": {
                        "type": "object",
                        "description": f"See ../bindings/{request_type}.ts for the exact DTO.",
                        "additionalProperties": True,
                    }
                }
            },
        }
    if contract_path:
        result["externalDocs"] = {
            "description": "Command contract",
            "url": f"../{contract_path}",
        }
    elif request_type or response_type:
        result["externalDocs"] = {
            "description": "Generated TypeScript DTO bindings",
            "url": "../bindings/",
        }
    if status == "planned":
        result["responses"]["200"]["description"] = "Planned response; not implemented."
    return result


def build_spec() -> dict:
    handlers = command_handlers()
    names = [name for _, name in handlers]
    if len(names) != len(set(names)):
        raise ValueError("Tauri command registry contains duplicate command names")
    registered = set(names)
    rows = contract_rows(registered)
    missing = sorted(registered - rows.keys())
    if missing:
        raise ValueError(f"Registered commands missing contract rows: {', '.join(missing)}")
    roadmap = ROADMAP.read_text(encoding="utf-8")
    for item in PLANNED:
        if item["name"] not in roadmap:
            raise ValueError(f"Planned API missing from roadmap: {item['name']}")

    paths = {}
    tag_names = set()
    for module, name in handlers:
        request, response, errors, status_cell, source = rows[name]
        status_text = status_cell.lower()
        if "🧪" in status_cell or "planned" in status_text:
            status = "planned"
        elif "debug only" in status_text:
            status = "debug-only"
        else:
            status = "implemented"
        request_type = type_name(request)
        response_type = type_name(response)
        for dto in (request_type, response_type):
            if dto and not (ROOT / "bindings" / f"{dto}.ts").is_file():
                raise ValueError(f"{name} references missing TypeScript binding: {dto}")
        tag = "Storage" if name in {"space_insights", "space_insights_preview", "junk_scan", "junk_preview", "junk_apply", "junk_undo", "junk_sweep", "junk_orphans_scan", "junk_system_scan", "junk_system_clean", "junk_index_refresh", "junk_index_status", "junk_nudge_set", "junk_optimize", "junk_cancel", "junk_history", "protected_paths_list", "protected_paths_add", "protected_paths_pick", "protected_paths_remove"} else TAGS.get(module, module.title())
        tag_names.add(tag)
        summary = name.replace("_", " ").capitalize()
        description = (
            f"Request: {clean_cell(request)}. "
            f"Response: {clean_cell(response)}. "
            f"Errors: {clean_cell(errors)}. "
            f"Contract status: {clean_cell(status_cell)}"
        )
        paths[f"/tauri/{name}"] = {
            "post": operation(
                name,
                tag,
                status,
                summary,
                description,
                request_type,
                response_type,
                source,
            )
        }

    for item in PLANNED:
        name = item["name"]
        if name in registered:
            raise ValueError(f"Planned command is already registered: {name}")
        tag_names.add(item["tag"])
        paths[f"/tauri/{name}"] = {
            "post": operation(
                name,
                item["tag"],
                "planned",
                item["summary"],
                item["description"],
                contract_path=item["source"],
            )
        }

    tags = [{"name": name} for name in sorted(tag_names)]
    return {
        "openapi": "3.1.0",
        "info": {
            "title": "FilePorter Tauri IPC API Catalog",
            "version": contract_version(),
            "description": (
                "Display-only catalog of implemented Tauri commands and proposed APIs. "
                "FilePorter does not expose these as HTTP routes. Subscribe to events "
                "through Tauri; see docs/contracts/events.md."
            ),
        },
        "externalDocs": {
            "description": "Tauri event contract",
            "url": "../docs/contracts/events.md",
        },
        "tags": tags,
        "paths": paths,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail if api/openapi.json is not regenerated from the current contracts",
    )
    args = parser.parse_args()
    try:
        rendered = json.dumps(build_spec(), indent=2, ensure_ascii=False) + "\n"
    except (IndexError, ValueError) as error:
        print(f"API catalog error: {error}", file=sys.stderr)
        return 1

    if args.check:
        if not OUTPUT.exists() or OUTPUT.read_text(encoding="utf-8") != rendered:
            print("api/openapi.json is stale; run python3 scripts/generate_api_catalog.py", file=sys.stderr)
            return 1
        print("API catalog matches the registered commands and contracts.")
        return 0

    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(rendered, encoding="utf-8")
    print(f"Wrote {OUTPUT.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
