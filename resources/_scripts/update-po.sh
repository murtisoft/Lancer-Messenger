#!/usr/bin/env bash
#================================================================================================
# Rebuilds resources/languages/en.po from the code: Tr.t/Tr.f in .slint, tr/tr_args in .rs.
# Only the header of the old file is kept. Text must be a literal inside the call: a string that
# reaches tr() only through a variable is not picked up.
#================================================================================================

set -euo pipefail
cd "$(dirname "$0")/../.."

po=resources/languages/en.po
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
crlf=0
if grep -q $'\r' "$po"; then crlf=1; fi

find app/src app/ui -type f \( -name '*.rs' -o -name '*.slint' \) | LC_ALL=C sort |
    LC_ALL=C xargs awk -v po="$po" -v crlf="$crlf" '
function out(s) { printf "%s%s\n", s, (crlf ? "\r" : "") }
function utf8(c) {
    if (c < 128) return sprintf("%c", c)
    if (c < 2048) return sprintf("%c%c", 192 + int(c / 64), 128 + c % 64)
    if (c < 65536) return sprintf("%c%c%c", 224 + int(c / 4096), 128 + int(c / 64) % 64, 128 + c % 64)
    return sprintf("%c%c%c%c", 240 + int(c / 262144), 128 + int(c / 4096) % 64, 128 + int(c / 64) % 64, 128 + c % 64)
}
# Rust and Slint "\u{b7}" becomes the character itself
function decode(s,   hex, c, i) {
    while (match(s, /\\u[{][0-9A-Fa-f]+[}]/)) {
        hex = tolower(substr(s, RSTART + 3, RLENGTH - 4)); c = 0
        for (i = 1; i <= length(hex); i++) c = c * 16 + index("0123456789abcdef", substr(hex, i, 1)) - 1
        s = substr(s, 1, RSTART - 1) utf8(c) substr(s, RSTART + RLENGTH)
    }
    return s
}
function scan(   re, s, id) {
    if (file == "") return
    s = buf
    re = (file ~ /\.slint$/ ? "Tr\\.[tf]" : "(^|[^A-Za-z0-9_])tr(_args)?") "[ \t\n]*\\([ \t\n]*\"([^\"\\\\]|\\\\(.|\n))*\""
    while (match(s, re)) {
        id = substr(s, RSTART, RLENGTH)
        s = substr(s, RSTART + RLENGTH)
        sub(/^[^"]*"/, "", id); sub(/"$/, "", id)
        gsub(/\\\n[ \t]*/, "", id)          # Rust line continuation
        gsub(/\\\047/, "\047", id)          # \x27 needs no escape in .po
        id = decode(id)
        if (!(id in refs)) order[++n] = id
        if (!((id, file) in seen)) {
            seen[id, file] = 1
            refs[id] = refs[id] " " file
        }
    }
}
{ sub(/\r$/, "") }
FILENAME == po {
    header[++h] = $0
    if ($0 == "") nextfile
    next
}
FNR == 1 { scan(); file = FILENAME; buf = ""; tests = 0; marked = 0 }
# skip test modules only: `#[cfg(test)]` also marks single functions in the middle of a file
marked && /^[ \t]*(pub[ \t]+)?mod[ \t]/ { tests = 1 }
{ marked = /^[ \t]*#\[cfg\(test\)\]/ }
!tests && !/^[ \t]*\/\// { buf = buf $0 "\n" }
END {
    scan()
    for (i = 1; i <= h; i++) out(header[i])
    for (i = 1; i <= n; i++) {
        id = order[i]
        out("#:" refs[id])
        out("msgid \"" id "\"")
        out("msgstr \"\"")
        if (i < n) out("")
    }
    printf "%d entries\n", n > "/dev/stderr"
}
' "$po" > "$tmp"

cp "$tmp" "$po"

read -p "Press Enter..."