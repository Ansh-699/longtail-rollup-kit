#!/usr/bin/env bash
# Secret scanner, adapted from Equinox: private material must never appear
# in tracked files, the working-tree diff or the built package.
#
# What counts as a secret here (narrow on purpose, to keep false positives
# near zero):
#   1. Keypair files (*keypair*.json, id.json) anywhere outside the
#      gitignored build and key directories.
#   2. 64-byte JSON arrays (the solana-keygen format) in any text file.
#   3. JWK private material ("kty" with a "d" value) in non-test source.
#   4. An API key assigned in source: a CoinGecko key (CG-...) or a literal
#      next to an x-cg-*-api-key header, outside tests.
#   5. Any .env or .dev.vars file other than .env.example.
#
# Exit 1 on any hit. Never prints the matched secret itself, only the file
# and line.
#
# Skipped: node_modules at any depth (an app or a worker has its own), and
# at the top level .git, target, dist, .keys and .local-rollup (the ledgers
# of scripts/local-rollup.sh, which hold the validators' own throwaway
# keys). All of them are gitignored.
#
#   scripts/secret-scan.sh [directory]     default: this repository
set -euo pipefail
cd "${1:-$(dirname "$0")/..}"

status=0
PRUNE=(\( -name node_modules -o -path ./.git -o -path ./target -o -path ./dist -o -path ./.keys -o -path ./.local-rollup \) -prune -o)
EXCLUDE=(--exclude-dir=node_modules --exclude-dir=.git --exclude-dir=target --exclude-dir=dist --exclude-dir=.keys --exclude-dir=.local-rollup)

# 1. Keypair files. cargo build-sbf writes program keypairs into
# target/deploy, which is gitignored and pruned above.
while IFS= read -r -d '' file; do
  status=1
  echo "SECRET VIOLATION: keypair-format file outside the gitignored directories: $file"
done < <(find . "${PRUNE[@]}" -type f \( -name "*keypair*.json" -o -name "id.json" \) -print0)

# 2. 64-byte keypair arrays in text files.
while IFS= read -r file; do
  line="$(grep -nE '\[ *[0-9]{1,3}( *, *[0-9]{1,3}){63} *\]' "$file" | head -1 | cut -d: -f1)"
  echo "SECRET VIOLATION (redacted): 64-byte keypair array in $file near line $line (contents withheld)"
  status=1
done < <(grep -rEl '\[ *[0-9]{1,3}( *, *[0-9]{1,3}){63} *\]' \
  --include="*.ts" --include="*.rs" --include="*.js" --include="*.mjs" --include="*.json" --include="*.md" --include="*.toml" --include="*.yml" --include="*.env*" \
  "${EXCLUDE[@]}" . 2>/dev/null || true)

# 3. JWK private keys in non-test source.
while IFS= read -r file; do
  case "$file" in
    *test*|*spec*) ;;
    *) if grep -E '"d"[[:space:]]*:[[:space:]]*"[A-Za-z0-9+/=_-]{20,}"' "$file" | grep -qE '"(kty|crv)"'; then
         echo "SECRET VIOLATION: JWK private key material (kty + d) in non-test source: $file"
         status=1
       fi ;;
  esac
done < <(grep -rEl '"(kty|crv)" *: *"OKP"' --include="*.ts" --include="*.rs" --include="*.js" --include="*.mjs" "${EXCLUDE[@]}" . 2>/dev/null || true)

# 4. API keys in source. Tests use obvious fakes (CG-secret, CG-demo-key).
while IFS= read -r hit; do
  file="${hit%%:*}"
  case "$file" in
    */tests/*|*/test/*|*.test.ts|./scripts/secret-scan.sh) ;;
    *) echo "SECRET VIOLATION (redacted): API key literal in $file line $(echo "$hit" | cut -d: -f2)"
       status=1 ;;
  esac
done < <(grep -rnE 'CG-[A-Za-z0-9]{20,}|x-cg-(demo|pro)-api-key["'"'"' ]*[:=,] *["'"'"'][A-Za-z0-9_-]{16,}' \
  --include="*.ts" --include="*.rs" --include="*.js" --include="*.mjs" --include="*.json" --include="*.md" --include="*.toml" --include="*.yml" \
  "${EXCLUDE[@]}" . 2>/dev/null || true)

# 5. Environment files.
while IFS= read -r -d '' file; do
  case "$file" in
    ./.env.example) ;;
    *) echo "SECRET VIOLATION: environment file in the tree: $file (keep values out of the repository)"
       status=1 ;;
  esac
done < <(find . "${PRUNE[@]}" -type f \( -name ".env" -o -name ".env.*" -o -name ".dev.vars" \) -print0)

# 6. The working-tree diff: the same keypair-array heuristic on changes only.
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  if git diff HEAD 2>/dev/null | grep -qE '^\+.*\[ *[0-9]{1,3}( *, *[0-9]{1,3}){63} *\]'; then
    echo "SECRET VIOLATION: keypair array added in the working-tree diff"
    status=1
  fi
fi

if [ "$status" -eq 0 ]; then
  echo "secret-scan: OK (no private material found)"
fi
exit "$status"
