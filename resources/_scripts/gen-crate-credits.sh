#!/usr/bin/env bash
#================================================================================================
# Writes resources/credits/crates.txt.
# Non rust third party content needs to be added manually to the credits folder.
#================================================================================================

set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="$PATH:$(cygpath -u "$USERPROFILE")/.cargo/bin"
command -v cargo-about >/dev/null || cargo install --locked cargo-about --features cli

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/about.toml" <<'TOML'
accepted = [
    "MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause", "BSD-3-Clause", "BSL-1.0", "ISC", "Zlib",
    "MPL-2.0", "NCSA", "Unicode-3.0",
    "LicenseRef-Slint-Royalty-free-2.0",
]
TOML

cat > "$tmp/about.hbs" <<'HBS'
{{#each licenses}}
=== {{{name}}}
{{#each used_by}}
{{crate.name}} {{crate.version}}
{{/each}}

{{{text}}}

{{/each}}
HBS

mkdir -p resources/credits
cargo about generate -c "$tmp/about.toml" "$tmp/about.hbs" -o resources/credits/crates.txt
echo "Done: resources/credits/crates.txt"
