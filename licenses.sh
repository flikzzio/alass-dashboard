#!/bin/sh
# Prints the licences of all crates that are linked into a Rust program, every text once.
#   licenses.sh path/to/Cargo.toml
# The crates have to be downloaded already, as they are after a build.
set -eu
tmp=$(mktemp -d)
cargo tree --locked --manifest-path "$1" -e normal,no-proc-macro --prefix none --no-dedupe -f '{p}|{l}|{r}' > "$tmp/tree"
# "name v1.0.0 (/folder)|MIT|https://..." becomes "name-1.0.0|MIT|https://...", without the program itself
sed -n '1!s/^\([^ ]*\) v\([^ |]*\)[^|]*/\1-\2/p' "$tmp/tree" | sort -u > "$tmp/crates"

src=$(echo "$CARGO_HOME"/registry/src/*/)
mkdir "$tmp/texts"
while IFS='|' read -r crate _; do
  ls -d "$src$crate" > /dev/null # stops here if it is missing
  find "$src$crate" -maxdepth 1 -type f \
    \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' -o -iname 'unlicense*' \) |
    sort | while read -r file; do
      sum=$(sha256sum "$file" | cut -c1-64)
      cp "$file" "$tmp/texts/$sum"
      echo "$crate" >> "$tmp/texts/$sum.crates"
    done
done < "$tmp/crates"

echo "Crates and their licences:"
echo
sed 's/|/, /g; s/, $//' "$tmp/crates"
for text in "$tmp"/texts/*.crates; do
  printf '\n%s\n' "--------------------------------------------------------------------------------"
  sort -u "$text" | paste -sd ' ' -
  printf '\n'
  cat "${text%.crates}"
done
rm -r "$tmp"
