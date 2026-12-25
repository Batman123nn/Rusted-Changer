#!/bin/sh
# Builds everything into dist/: the menu, the game part, cs2-dumper with its config, and offsets/.
# Replacing a file drops its capability, so always build through this script.
set -eu
cd "$(dirname "$0")"
dumper=${CS2_DUMPER:-../../cs2-dumper}
[ -f "$dumper/config.json" ] || {
    echo "cs2-dumper not found at $dumper. Get it with:" >&2
    echo "  git clone -b linux https://github.com/a2x/cs2-dumper.git $dumper" >&2
    exit 1
}
cargo build --release
(cd "$dumper" && cargo build --release)
mkdir -p dist/offsets
install -m 700 target/release/skinchanger dist/
install -m 600 "$dumper/config.json" dist/
# The capability lets these read other programs' memory, so only the owner may run them.
for file in target/release/skinchanger-core "$dumper/target/release/cs2-dumper"; do
    installed=dist/$(basename "$file")
    if cmp -s "$file" "$installed" && getcap "$installed" | grep -q cap_sys_ptrace=ep; then
        continue
    fi
    install -m 700 "$file" dist/
    sudo setcap cap_sys_ptrace=ep "$installed"
done
getcap dist/*
echo "Start it with $(pwd)/dist/skinchanger"
