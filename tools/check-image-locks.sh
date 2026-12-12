#!/usr/bin/env bash
# The npm packages the runtime image ships come from docker/*/package.json and
# their committed bun.lock (installed frozen; see the Dockerfile's image-deps
# stage). This keeps those manifests equal to their sources:
#
#   docker/framework-deps   each version equals what the monorepo's bun.lock
#                           resolves for that package
#   docker/example-ui-deps  dependencies equal examples/_shared/package.json's
#
# After changing either source, update the manifest here and regenerate its
# lockfile outside the workspace:
#   d=$(mktemp -d) && cp docker/<set>/package.json "$d" && (cd "$d" && bun install --lockfile-only) \
#     && cp "$d/bun.lock" docker/<set>/bun.lock
set -euo pipefail
cd "$(dirname "$0")/.."

status=0

read_dependencies() {
	jq -ceS -s '
		select(length == 1) | .[0].dependencies | objects |
		select(all(to_entries[]; (.key | length > 0) and (.value | type == "string")))
	' "$1" || {
		echo "::error file=$1::Expected one manifest with a dependencies object." >&2
		return 1
	}
}

framework=$(read_dependencies docker/framework-deps/package.json)
entries=$(jq -r 'to_entries[] | "\(.key)\t\(.value)"' <<<"$framework")
while IFS=$'\t' read -r name version; do
	[[ -n "$name" ]] || continue
	if ! grep -Fq "\"${name}@${version}\"" bun.lock; then
		resolved="$(grep -oE "\"${name//\//\\/}@[0-9][^\"]*\"" bun.lock | sort -u | tr '\n' ' ')"
		echo "::error file=docker/framework-deps/package.json::${name} is ${version} here but the monorepo resolves ${resolved:-nothing}"
		status=1
	fi
done <<<"$entries"

shared=$(read_dependencies examples/_shared/package.json)
image=$(read_dependencies docker/example-ui-deps/package.json)
if [[ "$shared" != "$image" ]]; then
	echo "::error file=docker/example-ui-deps/package.json::dependencies differ from examples/_shared/package.json"
	diff <(jq . <<<"$shared") <(jq . <<<"$image") || true
	status=1
fi

for set in framework-deps example-ui-deps opencode; do
	[[ -f "docker/$set/bun.lock" ]] || { echo "::error::docker/$set/bun.lock is missing"; status=1; }
done

exit "$status"
