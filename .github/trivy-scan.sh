#!/usr/bin/env bash
set -euo pipefail

title="Trivy scan"
repo_dir=""
appimage_file=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --title) title="$2"; shift 2 ;;
    --repo) repo_dir="$2"; shift 2 ;;
    --appimage) appimage_file="$2"; shift 2 ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/reports"

declare -a labels=()
declare -a paths=()

if [[ -n "$repo_dir" ]]; then
  labels+=("repository")
  paths+=("$repo_dir")
fi

if [[ -n "$appimage_file" ]]; then
  cp -- "$appimage_file" "$work/app.AppImage"
  chmod +x "$work/app.AppImage"
  mkdir -p "$work/appimage"
  (cd "$work/appimage" && "$work/app.AppImage" --appimage-extract >/dev/null)
  labels+=("appimage")
  paths+=("$work/appimage/squashfs-root")
fi

if [[ "${#labels[@]}" -eq 0 ]]; then
  echo "No scan targets provided." >&2
  exit 2
fi

for i in "${!labels[@]}"; do
  label="${labels[$i]}"
  target="${paths[$i]}"
  report="$work/reports/${label}.json"
  secret_report="$work/reports/${label}.secrets.json"

  echo "=== Trivy scan (vuln/misconfig): ${label} ==="
  trivy fs \
    --scanners vuln,misconfig \
    --severity HIGH,CRITICAL \
    --skip-dirs .git \
    --format json \
    --output "$report" \
    "$target"
  trivy convert --format table "$report"

  echo "=== Trivy scan (secret, all severities): ${label} ==="
  trivy fs \
    --scanners secret \
    --skip-dirs .git \
    --format json \
    --output "$secret_report" \
    "$target"
  trivy convert --format table "$secret_report"
done

python3 - "$title" "$work/reports" "${labels[@]}" <<'PY'
import json
import os
import pathlib
import sys

title = sys.argv[1]
reports_dir = pathlib.Path(sys.argv[2])
labels = sys.argv[3:]

rows = []
findings = []
total_critical = 0
total_high = 0
total_secrets = 0

for label in labels:
    data = json.loads((reports_dir / f"{label}.json").read_text(encoding="utf-8"))
    secret_data = json.loads((reports_dir / f"{label}.secrets.json").read_text(encoding="utf-8"))
    crit = 0
    high = 0
    secrets = 0
    for res in data.get("Results") or []:
        target = res.get("Target", "")
        for item in res.get("Vulnerabilities") or []:
            sev = item.get("Severity", "")
            if sev == "CRITICAL":
                crit += 1
            elif sev == "HIGH":
                high += 1
            if sev in ("CRITICAL", "HIGH"):
                findings.append((label, sev, "vuln", target, item.get("VulnerabilityID", ""), item.get("PkgName", ""), item.get("InstalledVersion", ""), item.get("FixedVersion", "")))
        for item in res.get("Misconfigurations") or []:
            sev = item.get("Severity", "")
            if sev == "CRITICAL":
                crit += 1
            elif sev == "HIGH":
                high += 1
            if sev in ("CRITICAL", "HIGH"):
                findings.append((label, sev, "misconfig", target, item.get("ID", ""), item.get("Title", ""), "", ""))
    for res in secret_data.get("Results") or []:
        target = res.get("Target", "")
        for item in res.get("Secrets") or []:
            sev = item.get("Severity", "UNKNOWN")
            secrets += 1
            findings.append((label, sev, "secret", target, item.get("RuleID", ""), item.get("Title", ""), "", ""))
    total_critical += crit
    total_high += high
    total_secrets += secrets
    rows.append((label, crit, high, secrets))

lines = [f"## {title}", "", "| Target | CRITICAL | HIGH | Secrets |", "| --- | ---: | ---: | ---: |"]
for label, crit, high, secrets in rows:
    lines.append(f"| `{label}` | {crit} | {high} | {secrets} |")
lines.append(f"| **Total** | **{total_critical}** | **{total_high}** | **{total_secrets}** |")

if findings:
    lines.extend(["", "| Target | Severity | Type | File | ID | Package / Title | Installed | Fixed |", "| --- | --- | --- | --- | --- | --- | --- | --- |"])
    for row in findings:
        escaped = [str(cell).replace("|", "\\|") for cell in row]
        lines.append("| " + " | ".join(escaped) + " |")

summary = "\n".join(lines) + "\n"
print(summary)

summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
if summary_path:
    with open(summary_path, "a", encoding="utf-8") as fh:
        fh.write(summary)

if total_critical > 0 or total_secrets > 0:
    print(
        f"Blocking due to {total_critical} CRITICAL finding(s) and {total_secrets} secret(s).",
        file=sys.stderr,
    )
    sys.exit(1)
PY
