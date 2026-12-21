#!/usr/bin/env bash
# Fails where the environment holds an exchange account's keys, in QF_API_KEY
# or QF_API_SECRET, the variables the command line and the tests read them from.
# A blank value counts as none, as it does there. CI runs this before the
# tests of a job, on whichever runner the job has: without keys no test can
# sign a request, so none reads an account or places an order (docs/ci.md,
# "The workers' sandbox"). It prints the names it finds, never a value.
set -euo pipefail

held=0
for name in QF_API_KEY QF_API_SECRET; do
    value=${!name:-}
    if [[ -n ${value//[[:space:]]/} ]]; then
        if [[ ${GITHUB_ACTIONS:-} == true ]]; then
            echo "::error title=exchange keys::$name is set on this runner, which is to hold no exchange's keys"
        else
            echo "error: $name is set, and this environment is to hold no exchange's keys" >&2
        fi
        held=1
    fi
done
if [[ $held -ne 0 ]]; then
    exit 1
fi
echo "QF_API_KEY and QF_API_SECRET are unset or blank: this runner holds no exchange's keys"
