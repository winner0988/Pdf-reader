#!/usr/bin/env bash
# Decides what a run of the Fuzz workflow does (.github/workflows/fuzz.yml, #909): which targets,
# and for how many seconds each. Prints two lines for $GITHUB_OUTPUT: targets=<JSON array> and
# seconds=<integer>. Prints nothing to stdout when it fails.
#
# Environment:
#   GITHUB_EVENT_NAME  pull_request, schedule or workflow_dispatch
#   FUZZ_TARGETS       every known target, separated by whitespace
#   INPUT_SECONDS      workflow_dispatch only: seconds per target
#   INPUT_TARGET       workflow_dispatch only: one target, or empty for all of them
#
# The inputs are free text. They are only compared here, never evaluated, and never printed back:
# a line break followed by "::" would be a workflow command.
set -euo pipefail

min_seconds=60 # 0 would mean "no limit" to libFuzzer
max_seconds=3600

fail() {
  echo "::error::$1" >&2
  exit 1
}

read -r -d '' -a targets <<< "${FUZZ_TARGETS:-}" || true
[ "${#targets[@]}" -gt 0 ] || fail "FUZZ_TARGETS is empty."
for target in "${targets[@]}"; do
  [[ "$target" =~ ^[a-z][a-z0-9_]*$ ]] || fail "FUZZ_TARGETS has a name that is not a fuzz target's."
done

case "${GITHUB_EVENT_NAME:-}" in
  pull_request) seconds=120 ;;
  schedule) seconds=1200 ;;
  workflow_dispatch)
    seconds="${INPUT_SECONDS:-}"
    # At most four digits and no leading zero, so the comparison below cannot overflow or read
    # the number as octal.
    if ! [[ "$seconds" =~ ^[1-9][0-9]{1,3}$ ]] || [ "$seconds" -lt "$min_seconds" ] || [ "$seconds" -gt "$max_seconds" ]; then
      fail "seconds must be a whole number from $min_seconds to $max_seconds, digits only."
    fi
    if [ -n "${INPUT_TARGET:-}" ]; then
      found=""
      for target in "${targets[@]}"; do
        if [ "$target" = "$INPUT_TARGET" ]; then found="$target"; fi
      done
      [ -n "$found" ] || fail "target must be empty or exactly one of: ${targets[*]}"
      targets=("$found")
    fi
    ;;
  *) fail "The Fuzz workflow has no plan for this event." ;;
esac

json=$(printf ',"%s"' "${targets[@]}")
echo "targets=[${json:1}]"
echo "seconds=$seconds"
