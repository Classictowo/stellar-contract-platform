#!/usr/bin/env python3
"""Render a bounded GitHub Actions job summary for one observatory command."""

import argparse
import json
import os
import sys

MAX_ITEMS = 10
MAX_CELL = 160
MAX_REPORT_BYTES = 8 * 1024 * 1024


def clean(value, limit=MAX_CELL):
    text = "" if value is None else str(value)
    text = "".join(ch if ch.isprintable() else " " for ch in text)
    text = " ".join(text.split())
    if len(text) > limit:
        text = text[: limit - 1].rstrip() + "…"
    return text


def escape_cell(value, limit=MAX_CELL):
    return clean(value, limit).replace("\\", "\\\\").replace("|", "\\|")


def table_row(*cells):
    return "| " + " | ".join(escape_cell(cell) for cell in cells) + " |"


def load_report(path):
    if not path or not os.path.isfile(path):
        return None, "unavailable"
    try:
        if os.path.getsize(path) > MAX_REPORT_BYTES:
            return None, "too large for a job summary"
        with open(path, encoding="utf-8") as handle:
            return json.load(handle), None
    except (OSError, ValueError):
        return None, "unreadable"


def bounded_items(lines, title, headers, items):
    total = len(items)
    shown = items[:MAX_ITEMS]
    lines.append(f"### {title}")
    lines.append("")
    if not shown:
        lines.append("_None._")
        return
    lines.append("| " + " | ".join(headers) + " |")
    lines.append("| " + " | ".join("---" for _ in headers) + " |")
    for item in shown:
        lines.append(table_row(*item))
    if total > len(shown):
        lines.append("")
        lines.append(
            f"_Showing the first {len(shown)} of {total} items; "
            "see the full step log and report for the complete list._"
        )


def render_findings(command, data, lines):
    if command == "inspect":
        audit = data.get("audit")
        if not isinstance(audit, dict):
            lines.append("No audit findings were reported (run with `security: true` to enable the bounded heuristics).")
            return
        status = clean(audit.get("status", "unknown"), 20)
        findings = audit.get("findings")
        findings = findings if isinstance(findings, list) else []
        lines.append(f"Audit status: `{status}`.")
        lines.append("")
        items = []
        for finding in findings:
            if not isinstance(finding, dict):
                continue
            items.append(
                (
                    finding.get("severity"),
                    finding.get("id"),
                    finding.get("path") or "-",
                    finding.get("message"),
                )
            )
        bounded_items(lines, "Top findings", ("Severity", "Rule", "Path", "Finding"), items)
    elif command == "diff":
        summary = data.get("summary")
        summary = summary if isinstance(summary, dict) else {}
        lines.append(
            "Changes: total {total} (breaking {breaking}, non-breaking {non_breaking}, informational {informational}).".format(
                total=clean(summary.get("total", 0), 20),
                breaking=clean(summary.get("breaking", 0), 20),
                non_breaking=clean(summary.get("non_breaking", 0), 20),
                informational=clean(summary.get("informational", 0), 20),
            )
        )
        lines.append("")
        changes = data.get("changes")
        changes = changes if isinstance(changes, list) else []
        items = []
        for change in changes:
            if not isinstance(change, dict):
                continue
            items.append(
                (
                    change.get("severity"),
                    change.get("kind"),
                    change.get("path"),
                    change.get("detail"),
                )
            )
        bounded_items(lines, "Top changes", ("Severity", "Kind", "Path", "Detail"), items)
    elif command == "compat":
        status = clean(data.get("status", "unknown"), 20)
        lines.append(f"Compatibility status: `{status}`.")
        lines.append("")
        reasons = data.get("reasons")
        reasons = reasons if isinstance(reasons, list) else []
        items = []
        for reason in reasons:
            if not isinstance(reason, dict):
                continue
            items.append(
                (
                    "yes" if reason.get("breaking") else "no",
                    reason.get("path"),
                    reason.get("message"),
                )
            )
        bounded_items(lines, "Compatibility reasons", ("Breaking", "Path", "Reason"), items)
    elif command == "verify":
        status = clean(data.get("status", "unknown"), 40)
        lines.append(f"Verification status: `{status}`.")
        lines.append("")
        lines.append("| Field | Value |")
        lines.append("| --- | --- |")
        rows = (
            ("Contract", data.get("contract_id")),
            ("Network", data.get("network")),
            ("Local SHA-256", data.get("local_wasm_hash")),
            ("Deployed SHA-256", data.get("deployed_wasm_hash") or "-"),
            ("Detail", data.get("detail")),
        )
        for label, value in rows:
            lines.append(table_row(label, value))
    else:
        lines.append("See the step log for the command output.")


def render_sarif(document, lines, command):
    runs = document.get("runs")
    runs = runs if isinstance(runs, list) else []
    items = []
    total = 0
    for run in runs:
        if not isinstance(run, dict):
            continue
        results = run.get("results")
        if not isinstance(results, list):
            continue
        for result in results:
            if not isinstance(result, dict):
                continue
            total += 1
            message = result.get("message")
            message = message.get("text") if isinstance(message, dict) else message
            location = "-"
            locations = result.get("locations")
            if isinstance(locations, list) and locations and isinstance(locations[0], dict):
                physical = locations[0].get("physicalLocation")
                if isinstance(physical, dict):
                    artifact = physical.get("artifactLocation")
                    if isinstance(artifact, dict) and artifact.get("uri"):
                        location = artifact.get("uri")
            items.append((result.get("level") or "-", result.get("ruleId"), location, message))
    lines.append(f"SARIF results: {total} across {len(runs)} run(s) for `{clean(command, 40)}`.")
    lines.append("")
    bounded_items(lines, "Top SARIF results", ("Level", "Rule", "Location", "Message"), items)


def validate_sarif(path):
    if not path or not os.path.isfile(path):
        return "SARIF file is missing"
    try:
        if os.path.getsize(path) > MAX_REPORT_BYTES:
            return "SARIF file is too large"
        with open(path, encoding="utf-8") as handle:
            document = json.load(handle)
    except (OSError, ValueError):
        return "SARIF file is not valid JSON"
    if not isinstance(document, dict) or document.get("version") != "2.1.0":
        return "document is not SARIF 2.1.0"
    runs = document.get("runs")
    if not isinstance(runs, list) or not runs:
        return "SARIF document has no runs"
    for run in runs:
        if not isinstance(run, dict):
            return "SARIF run is not an object"
        if not isinstance(run.get("tool"), dict):
            return "SARIF run has no tool"
        if not isinstance(run.get("results"), list):
            return "SARIF run has no results list"
    return None


def render(command, exit_code, report_path):
    command = clean(command or "unknown", 40)
    status = "passed" if exit_code == 0 else "failed"
    report_name = clean(os.path.basename(report_path) if report_path else "not written", 80)
    lines = [
        f"## Stellar Contract Observatory: {command}",
        "",
        "| Result | Exit code | Report |",
        "| --- | --- | --- |",
        table_row(status, str(exit_code), report_name),
        "",
    ]

    document, problem = load_report(report_path)
    if problem is not None:
        lines.append(f"_Report {problem}; see the full step log for details._")
    elif not isinstance(document, dict):
        lines.append("_Report has an unexpected shape; see the full step log for details._")
    elif document.get("kind") == "error":
        code = escape_cell(document.get("code", "error"), 60)
        lines.append(f"Error code: `{code}`. Details are in the step log.")
    elif isinstance(document.get("runs"), list):
        render_sarif(document, lines, command)
    else:
        data = document.get("data")
        data = data if isinstance(data, dict) else {}
        render_findings(command, data, lines)
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--command", default="")
    parser.add_argument("--exit-code", type=int, default=1)
    parser.add_argument("--report", default="")
    parser.add_argument("--validate-sarif", metavar="PATH", default="")
    args = parser.parse_args(argv)
    if args.validate_sarif:
        problem = validate_sarif(args.validate_sarif)
        if problem:
            sys.stderr.write(f"error: {problem}\n")
            return 1
        return 0
    sys.stdout.write(render(args.command, args.exit_code, args.report))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
