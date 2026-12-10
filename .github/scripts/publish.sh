#!/usr/bin/env bash
# Publication progressive d'une version (tag vX.Y.Z) : signe chaque fichier
# donné (minisign → <fichier>.minisig), vérifie la signature avec la clé
# publique du dépôt, puis ajoute fichiers et signatures à la version GitHub
# du tag (en remplaçant ceux d'une tentative précédente).
# Usage : .github/scripts/publish.sh fichier...
# Environnement : GH_TOKEN, MINISIGN_SECRET_KEY, GITHUB_REF_NAME.
set -euo pipefail
if [ -z "${MINISIGN_SECRET_KEY:-}" ]; then
    echo "::error::Secret MINISIGN_SECRET_KEY absent (Settings > Secrets and variables > Actions)"
    exit 1
fi
if ! command -v minisign >/dev/null; then
    sudo apt-get update -qq
    sudo apt-get install -y -qq --no-install-recommends minisign
fi
key="$RUNNER_TEMP/minisign.key"
trap 'rm -f "$key"' EXIT
printf '%s\n' "$MINISIGN_SECRET_KEY" > "$key"
sigs=()
for f in "$@"; do
    minisign -S -s "$key" -m "$f" -t "Oxyterm $GITHUB_REF_NAME $(basename "$f")"
    minisign -V -p .github/minisign.pub -m "$f"
    sigs+=("$f.minisig")
done
gh release upload "$GITHUB_REF_NAME" "$@" "${sigs[@]}" --clobber
