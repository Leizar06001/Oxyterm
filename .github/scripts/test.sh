#!/usr/bin/env bash
# Lance les tests (arguments passés à `cargo test`). En cas d'échec, les
# tests en échec et leurs messages deviennent des annotations GitHub,
# lisibles sur la page de l'exécution sans ouvrir le journal.
set -o pipefail
if cargo test "$@" 2>&1 | tee test.log; then
    exit 0
fi
grep -E "^test .* FAILED$|panicked at|^---- .* stdout ----$|^\s+(left|right):|assertion" test.log \
    | head -30 \
    | while IFS= read -r line; do echo "::error::${line//%/%25}"; done
exit 1
