#!/usr/bin/env bash
# Builds consent.js and rules.txt from a release of autoconsent. Needs Node.js. Usage: update.sh [version]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
version="${1:-$(sed -n 's/^\/\* autoconsent \([0-9.]*\).*/\1/p;q' consent.js)}"
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT
npm install --prefix "${work}" --ignore-scripts --no-audit --no-fund --silent \
  "@duckduckgo/autoconsent@${version}" esbuild@0.28.0
package="${work}/node_modules/@duckduckgo/autoconsent"
cp consent.ts "${work}/"
node - "${package}" "${work}" <<'JS'
const fs = require('fs'), [, , from, work] = process.argv;
const { autoconsent } = JSON.parse(fs.readFileSync(`${from}/rules/rules.json`, 'utf8'));
const rules = autoconsent.map(({ test, comment, _metadata, ...rule }) => rule);
const line = list => list.map(rule => JSON.stringify(rule)).join();
const pattern = rule => rule.runContext?.urlPattern, sites = rules.filter(pattern);
// Line 1: rules for every page, line 2: rules for frames, then one line for every website.
fs.writeFileSync('rules.txt', [line(rules.filter(rule => !pattern(rule))), line(rules.filter(rule => rule.runContext?.frame)), ...sites.map(rule => line([rule]))].join('\n') + '\n');
fs.writeFileSync(`${work}/sites.json`, JSON.stringify(sites.map(pattern)));
console.log(`${rules.length} rules, ${sites.length} of them for single websites`);
JS
node "${work}/node_modules/esbuild/bin/esbuild" "${work}/consent.ts" --bundle --minify --format=iife --target=chrome120 \
  "--alias:autoconsent=${package}" --log-level=warning --outfile="${work}/consent.js"
{
  echo "/* autoconsent ${version}, MPL-2.0, source: https://www.npmjs.com/package/@duckduckgo/autoconsent/v/${version}, combined with consent.ts of FLK */"
  cat "${work}/consent.js"
} > consent.js
cp "${package}/LICENSE" LICENSE-autoconsent.txt
