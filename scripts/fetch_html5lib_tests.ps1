# Fetches the html5lib tree-construction conformance suite used by
# crates/nirvana_html/tests/tree_construction_test.rs.
#
# Upstream moved these tests to web-platform-tests (html/syntax/parsing) in commit
# 224991e; the tree-construction and tokenizer tests are taken from the commit just
# before that move. (Later tokenizer tests add processing instructions, a spec change
# browsers do not ship yet.)
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts/fetch_html5lib_tests.ps1

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root "crates\nirvana_html\tests\html5lib-tests"
$pinned = "224991e~1"

if (-not (Test-Path $dest)) {
    git clone https://github.com/html5lib/html5lib-tests.git $dest
}
Push-Location $dest
try {
    git fetch --quiet origin
    git checkout --quiet $pinned -- tree-construction tokenizer
    git reset --quiet
    $count = (Get-ChildItem tree-construction -Filter *.dat | Measure-Object).Count
    Write-Host "html5lib-tests ready: $count tree-construction files at $pinned"
} finally {
    Pop-Location
}
