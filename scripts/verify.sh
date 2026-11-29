#!/usr/bin/env bash
# Canonical verification entry point for this workspace.
#
# Foundry runs scripts/verify.sh for the code test, review and merge stages when
# it exists. The capsule image only ships a bare Ubuntu userland, so this script
# makes a Rust toolchain and a C toolchain available before running the tests.
# On a normal developer machine with rustup and a system compiler installed it
# finds both and goes straight to the test run.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TOOLS="${TMPDIR:-/tmp}/foundry-toolchain"
mkdir -p "$TOOLS/bin"

# rustc links every test binary and the `ring` / `libsqlite3-sys` build scripts
# compile C, so a working `cc`/`ar` pair is mandatory. Zig is a self-contained
# userspace toolchain and needs no root or system packages.
if ! command -v cc >/dev/null 2>&1; then
    if [ ! -x "$TOOLS/zig/zig" ]; then
        echo "==> fetching C toolchain" >&2
        curl -fsSL -o "$TOOLS/zig.tar.xz" \
            https://ziglang.org/download/0.13.0/zig-linux-x86_64-0.13.0.tar.xz
        # The image has no xz binary, so fall back to Python's lzma support.
        if ! tar -C "$TOOLS" -xf "$TOOLS/zig.tar.xz" 2>/dev/null; then
            python3 - "$TOOLS/zig.tar.xz" "$TOOLS" <<'PY'
import sys
import tarfile

with tarfile.open(sys.argv[1], "r:xz") as archive:
    archive.extractall(sys.argv[2], filter="data")
PY
        fi
        ln -sfn "zig-linux-x86_64-0.13.0" "$TOOLS/zig"
    fi
    # cc-rs passes the Rust host triple to clang-style compilers; zig wants the
    # short form, so translate that one argument.
    cat >"$TOOLS/bin/cc" <<EOF
#!/usr/bin/env bash
args=()
for arg in "\$@"; do
    case "\$arg" in
        --target=x86_64-unknown-linux-gnu) args+=("--target=x86_64-linux-gnu") ;;
        *) args+=("\$arg") ;;
    esac
done
exec "$TOOLS/zig/zig" cc "\${args[@]}"
EOF
    printf '#!/usr/bin/env bash\nexec "%s/zig/zig" ar "$@"\n' "$TOOLS" >"$TOOLS/bin/ar"
    printf '#!/usr/bin/env bash\nexec "%s/zig/zig" ranlib "$@"\n' "$TOOLS" >"$TOOLS/bin/ranlib"
    chmod +x "$TOOLS/bin/cc" "$TOOLS/bin/ar" "$TOOLS/bin/ranlib"
    export CC="$TOOLS/bin/cc"
    export AR="$TOOLS/bin/ar"
fi
export PATH="$TOOLS/bin:$PATH"

# rustup honors rust-toolchain.toml (channel 1.93.1).
if [ -d "$HOME/.cargo/bin" ]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi
if ! command -v cargo >/dev/null 2>&1; then
    echo "==> installing Rust toolchain" >&2
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
        sh -s -- -y --profile minimal --default-toolchain none --no-modify-path
    export PATH="$HOME/.cargo/bin:$PATH"
fi

# Verification builds keep no incremental state and no debug info: the capsule
# disk is small and test backtraces do not need symbols.
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_PROFILE_TEST_DEBUG=0

cargo test --workspace
