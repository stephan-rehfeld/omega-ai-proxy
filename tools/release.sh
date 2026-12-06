#!/bin/bash
# Erzeugt ein öffentliches Release: einen Commit auf dem Branch "github-main", der den Dateibaum
# von main zu dieser Version enthält, und daran den Tag vX.Y.Z. Die Historie von main geht nicht mit:
# Der erste Release-Commit hat keinen Vorgänger, jeder weitere hängt am vorigen Release. So zeigt
# das öffentliche Repo eine Folge von Versionen, je ein Commit.
#
#   tools/release.sh 1.3.0
#   git push github github-main:main v1.3.0   # danach von Hand; auf GitHub heißt er main
#
# Vorher: version in Cargo.toml und ein Abschnitt "## 1.3.0" in CHANGELOG.md auf main committet.
# Das Skript pusht nichts.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="${1:?Version angeben, etwa: tools/release.sh 1.3.0}"
TAG="v$VERSION"
fail() { echo "release: $*" >&2; exit 1; }

[ "$(git branch --show-current)" = main ] || fail "nur von main aus"
[ -z "$(git status --porcelain)" ] || fail "Arbeitsverzeichnis nicht sauber"
cargo_version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ "$cargo_version" = "$VERSION" ] || fail "Cargo.toml hat version = \"$cargo_version\", nicht $VERSION"
grep -q "^## $VERSION\b" CHANGELOG.md || fail "CHANGELOG.md hat keinen Abschnitt \"## $VERSION\""
git rev-parse -q --verify "refs/tags/$TAG" >/dev/null && fail "Tag $TAG gibt es schon"

# Nichts von einer bestimmten Installation und keine Platzhalter für GitHub
blocked='ohm-hochschule|ohmportal|ai-bme|orclisenabled|sso\.cs\.|mailgw|hofmannol|git\.efi\.th-nuernberg|github\.com/OWNER|ghcr\.io/OWNER|ghcr\.io/<owner>'
if git grep -n -I -E "$blocked" HEAD -- . ':!tools/release.sh' ':!proxy/src/config.rs'; then
  fail "der Dateibaum enthält, was nicht öffentlich werden soll (siehe oben)"
fi
for f in $(git ls-files private 2>/dev/null); do fail "private/ ist versioniert: $f"; done

tree=$(git rev-parse HEAD^{tree})
# Abschnitt der Version aus CHANGELOG.md, ohne Leerzeilen am Anfang
notes=$(awk -v v="## $VERSION" '$0 ~ "^"v {on=1; next} /^## / && on {exit} on' CHANGELOG.md | sed '/./,$!d')
message=$(printf 'Omega AI Proxy %s\n\n%s\n' "$VERSION" "$notes")
if parent=$(git rev-parse -q --verify refs/heads/github-main); then
  [ "$(git rev-parse "$parent^{tree}")" != "$tree" ] || fail "github-main enthält diesen Stand schon"
  commit=$(git commit-tree "$tree" -p "$parent" -m "$message")
else
  commit=$(git commit-tree "$tree" -m "$message")
fi
git update-ref refs/heads/github-main "$commit" ${parent:+"$parent"}
git tag -a "$TAG" "$commit" -m "Omega AI Proxy $VERSION"

echo "release: $TAG -> $(git log -1 --format='%h %s' "$commit")"
echo "release: Dateibaum von main $(git rev-parse --short HEAD)"
echo "Veröffentlichen: git push <github> github-main:main $TAG"
