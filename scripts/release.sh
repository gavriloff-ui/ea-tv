#!/usr/bin/env bash
# Подготовка релиза EA-TV: bump версии, запись в CHANGELOG, коммит, тег, push.
#
# Сборку и публикацию делает CI: .github/workflows/release.yml срабатывает на
# пуш тега v* — собирает на Windows (cargo test + cargo build --release),
# создаёт GitHub Release с ea-tv-server.exe, ea-tv-player.exe, SHA256SUMS.txt
# и заметками из записи CHANGELOG.
#
# Использование (из корня репозитория):
#   ./scripts/release.sh 0.8.0 "кратко что в релизе" ["пункт 2" ...]
#
# Что делает:
#   1. проверяет, что дерево изменений чистое и тега ещё нет;
#   2. bump версии: Cargo.toml (workspace) + Cargo.lock (player/server/shared);
#   3. запись «## vX.Y.Z — дата» в CHANGELOG.md (новые сверху);
#   4. коммит, аннотированный тег, push текущей ветки и тега.
#
# Требования: git (bash работает и под Git-bash на Windows).
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

if [ "$#" -lt 2 ]; then
  echo "Использование: $0 <версия X.Y.Z> <заметки релиза — один или несколько пунктов>" >&2
  exit 1
fi

version="$1"; shift
notes=("$@")

if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Ошибка: версия должна быть вида X.Y.Z (получено: $version)" >&2
  exit 1
fi
tag="v$version"

# --- проверки: чистое дерево, отсутствие тега ---
if [ -n "$(git status --porcelain)" ]; then
  echo "Ошибка: есть незакоммиченные изменения — сначала сделайте коммит:" >&2
  git status --short >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
  echo "Ошибка: тег $tag уже существует локально" >&2
  exit 1
fi
if [ -n "$(git ls-remote --tags origin "refs/tags/$tag" | grep "refs/tags/$tag$")" ]; then
  echo "Ошибка: тег $tag уже существует на remote" >&2
  exit 1
fi

# --- bump версии в Cargo.toml (workspace) ---
old_version="$(awk '/^\[workspace.package\]/{f=1} f&&/^version = "/{match($0, /"[^"]+"/); print substr($0, RSTART+1, RLENGTH-2); exit}' Cargo.toml)"
if [ -z "$old_version" ]; then
  echo "Ошибка: не нашлась версия workspace в Cargo.toml" >&2
  exit 1
fi
if [ "$old_version" = "$version" ]; then
  echo "Ошибка: текущая версия уже $version" >&2
  exit 1
fi
count="$(grep -c '^version = "' Cargo.toml)"
if [ "$count" -ne 1 ]; then
  echo "Ошибка: в Cargo.toml ожидалась одна строка version, найдено $count — правьте вручную" >&2
  exit 1
fi
sed -i "s/^version = \"$old_version\"/version = \"$version\"/" Cargo.toml
echo "Cargo.toml: $old_version -> $version"

# --- bump версии в Cargo.lock (только пакеты workspace) ---
awk -v new="$version" '
  /^name = "(player|server|shared)"$/ { pkg = 1; print; next }
  pkg && /^version = "/ { printf "version = \"%s\"\n", new; pkg = 0; next }
  { print }
' Cargo.lock > Cargo.lock.tmp && mv Cargo.lock.tmp Cargo.lock
echo "Cargo.lock: player/server/shared -> $version"

# --- запись в CHANGELOG.md (секция выше последней версии) ---
EATV_TAG="$tag" EATV_DATE="$(date +%F)" EATV_NOTES="$(printf '%s\n' "${notes[@]}")" \
awk '
  BEGIN { inserted = 0 }
  !inserted && /^## / {
    print "## " ENVIRON["EATV_TAG"] " — " ENVIRON["EATV_DATE"]
    n = split(ENVIRON["EATV_NOTES"], arr, "\n")
    for (i = 1; i <= n; i++) if (arr[i] != "") print "- " arr[i]
    print ""
    inserted = 1
  }
  { print }
' CHANGELOG.md > CHANGELOG.md.tmp && mv CHANGELOG.md.tmp CHANGELOG.md
echo "CHANGELOG.md: добавлена секция $tag"

# --- коммит, тег, push ---
joined="$(printf '%s; ' "${notes[@]}")"; joined="${joined%; }"
git add Cargo.toml Cargo.lock CHANGELOG.md
git commit -m "$tag: $joined"
git tag -a "$tag" -m "EA-TV $tag"
git push origin HEAD
git push origin "$tag"

echo
echo "Тег $tag запушен. CI собирает и публикует релиз:"
echo "  https://github.com/gavriloff-ui/ea-tv/actions"
echo "По итогам: https://github.com/gavriloff-ui/ea-tv/releases/tag/$tag"
