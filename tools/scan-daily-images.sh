#!/usr/bin/env bash
# Store results only after both scanners finish and Trivy returns a report.
set -euo pipefail

checks='{}'
for image in "$@"; do
    name="$(echo "$image" | tr '/:' '__')"
    status=failed
    if syft scan "registry:$image" -q -o "cyclonedx-json=sbom-$name.json" &&
        trivy sbom -q --format json --severity MEDIUM,HIGH,CRITICAL \
            --ignorefile .trivyignore.yaml "sbom-$name.json" > "trivy-$name.tmp" &&
        jq -e '.SchemaVersion == 2' "trivy-$name.tmp" >/dev/null; then
        mv "trivy-$name.tmp" "results/trivy-$name.json"
        status=passed
    else
        echo "::warning::Image scan incomplete for $image"
    fi
    checks="$(jq --arg image "$image" --arg status "$status" '.[$image] = $status' <<<"$checks")"
done
echo "$checks" > results/image-checks.json
