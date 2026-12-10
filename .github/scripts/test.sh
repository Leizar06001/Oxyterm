#!/usr/bin/env bash
# Lance les tests (arguments passés à `cargo test`). En cas d'échec, les
# tests en échec et leurs messages deviennent des annotations GitHub,
# lisibles sur la page de l'exécution sans ouvrir le journal.
set -o pipefail
if cargo test "$@" 2>&1 | tee test.log; then
    exit 0
fi
# Ligne « panicked at » et les deux suivantes (le message de l'assertion).
grep -E -A2 "panicked at" test.log | grep -v "^--$" > failures.log || true
grep -E "^test .* FAILED$" test.log >> failures.log || true
head -40 failures.log \
    | while IFS= read -r line; do echo "::error::${line//%/%25}"; done
exit 1
