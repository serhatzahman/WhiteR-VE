#!/usr/bin/env bash
set -euo pipefail

# Copies docs/wiki to the wiki of the GitHub repository. GitHub creates the wiki only when its first
# page is saved in the browser (Wiki > Create the first page), and on a free plan only for public
# repositories.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
remote="${1:-https://github.com/serhatzahman/WhiteR-VE.wiki.git}"
work="$(mktemp -d)"
trap 'rm -rf -- "${work:?}"' EXIT

git clone --quiet --depth 1 "${remote}" "${work}/wiki"
cd "${work}/wiki"
git rm -rq --ignore-unmatch .
cp -R "${root}/docs/wiki/." .
# Pages of a wiki are linked without their file extension. Pictures need the whole address, because
# the first page is also shown one level higher.
sed -i -E -e 's/\]\(([A-Za-z-]+)\.md(#[^)]*)?\)/](\1\2)/g' \
    -e "s#(\]\(|src=\")images/#\1${remote%.wiki.git}/wiki/images/#g" ./*.md
git add -A
if git diff --cached --quiet; then
    echo "The wiki is up to date."
    exit 0
fi
git -c user.name="$(git -C "${root}" config user.name)" \
    -c user.email="$(git -C "${root}" config user.email)" \
    commit --quiet -m "Update from docs/wiki"
git push --quiet origin HEAD
echo "The wiki was updated."
