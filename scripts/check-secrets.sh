#!/usr/bin/env bash
# Scan muxel for accidentally committed or staged secrets using Betterleaks v2.
#
#   scripts/check-secrets.sh                  # validate config + scan git history
#   scripts/check-secrets.sh --git            # same as default (includes commit messages & merges)
#   scripts/check-secrets.sh --revision A..B  # scan a specific commit range
#   scripts/check-secrets.sh --staged         # scan staged diff only (for pre-commit hooks)
#   scripts/check-secrets.sh --working-tree   # scan current working-tree files (`betterleaks fs`)
#   scripts/check-secrets.sh --all            # validate config + scan git history + working tree
#   scripts/check-secrets.sh --check-config   # validate `.betterleaks.toml` only
#
# Betterleaks v2 is required because `.betterleaks.toml` relies on v2's additive
# global `prefilter` and `filter` inheritance (v1 overwrote built-in filters).
# If `betterleaks` v2 is already on PATH (or set via BETTERLEAKS_BIN), it is
# used directly; otherwise a pinned, SHA-256-verified release binary is cached
# under `target/tools/` (git-ignored).
#
# Scans run detection-only with `--redact` (provider validation/analysis is
# forced off so candidates are never sent to external APIs).
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
config="$repo_root/.betterleaks.toml"

# Pinned upstream release and SHA-256 digests from checksums.txt.
BETTERLEAKS_VERSION="2.0.3"
SHA256_DARWIN_ARM64="66b4ee570aeb0a8183503c89f39c5f619a526756ddc07ceaf67e7903754b7fce"
SHA256_DARWIN_X64="3a6dd8b2ccef0d6afedb5cffa32b5fcdafd19dda249f4df6a7366ab3f3c364a4"
SHA256_LINUX_ARM64="8790663ed57553f56aa8b750773c745fc900a5bf88055a224317fea37f096927"
SHA256_LINUX_X64="08300905d9c526a19712779ba05084a734ed9fdcc633da72a8ec4a708a6ba2ac"
SHA256_WINDOWS_ARM64="c53585ba82ebcf6e04a02e9e0fa79b9742038c8d64d0449659c2ab3559aa95be"
SHA256_WINDOWS_X64="16a54819cfa171e42f71ff2814ae88c4bd6d29761b53d2c62b0d0b50f059b2f6"

log() { printf '%s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

usage() {
    awk 'NR>1 && /^#/ {sub(/^# ?/, ""); print; next} NR>1 {exit}' "${BASH_SOURCE[0]}"
    exit "${1:-0}"
}

is_betterleaks_v2() {
    local bin="$1"
    local ver
    ver="$("$bin" version 2>/dev/null | head -n 1 | tr -d '\r' | sed 's/^[vV]//')" || return 1
    case "$ver" in
        *-*) return 1 ;;
    esac
    if [[ "$ver" =~ ^([0-9]+)\.[0-9]+\.[0-9]+$ ]] && [ "${BASH_REMATCH[1]}" -ge 2 ]; then
        return 0
    fi
    return 1
}

sha256_file() {
    local path="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$path" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$path" | awk '{print $1}'
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$path" | awk '{print $NF}'
    else
        die "no SHA-256 tool found (need sha256sum, shasum, or openssl)"
    fi
}

detect_platform() {
    local os arch
    case "$(uname -s)" in
        Linux) os="linux" ;;
        Darwin) os="darwin" ;;
        MINGW* | MSYS* | CYGWIN*) os="windows" ;;
        *) die "unsupported OS: $(uname -s)" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch="x64" ;;
        aarch64 | arm64) arch="arm64" ;;
        *) die "unsupported architecture: $(uname -m)" ;;
    esac
    printf '%s %s\n' "$os" "$arch"
}

expected_sha256() {
    case "$1" in
        darwin_arm64)  printf '%s\n' "$SHA256_DARWIN_ARM64" ;;
        darwin_x64)    printf '%s\n' "$SHA256_DARWIN_X64" ;;
        linux_arm64)   printf '%s\n' "$SHA256_LINUX_ARM64" ;;
        linux_x64)     printf '%s\n' "$SHA256_LINUX_X64" ;;
        windows_arm64) printf '%s\n' "$SHA256_WINDOWS_ARM64" ;;
        windows_x64)   printf '%s\n' "$SHA256_WINDOWS_X64" ;;
        *) die "no pinned checksum for platform: $1" ;;
    esac
}

BETTERLEAKS=""

ensure_betterleaks() {
    if [ -n "${BETTERLEAKS_BIN:-}" ]; then
        [ -x "$BETTERLEAKS_BIN" ] || die "BETTERLEAKS_BIN is not executable: $BETTERLEAKS_BIN"
        is_betterleaks_v2 "$BETTERLEAKS_BIN" \
            || die "BETTERLEAKS_BIN ($BETTERLEAKS_BIN) must be Betterleaks v2.0.0 or newer"
        BETTERLEAKS="$BETTERLEAKS_BIN"
        return
    fi

    local path_bin
    if path_bin="$(command -v betterleaks 2>/dev/null)" && is_betterleaks_v2 "$path_bin"; then
        BETTERLEAKS="$path_bin"
        return
    fi

    local os arch ext bin_name
    read -r os arch <<<"$(detect_platform)"
    if [ "$os" = "windows" ]; then
        ext="zip"
        bin_name="betterleaks.exe"
    else
        ext="tar.gz"
        bin_name="betterleaks"
    fi

    local cache_dir="$repo_root/target/tools/betterleaks-$BETTERLEAKS_VERSION"
    local cached="$cache_dir/$bin_name"
    if [ -x "$cached" ] && is_betterleaks_v2 "$cached"; then
        BETTERLEAKS="$cached"
        return
    fi

    command -v curl >/dev/null 2>&1 || die "curl not found — install Betterleaks v2 or curl"

    local asset="betterleaks_${BETTERLEAKS_VERSION}_${os}_${arch}.${ext}"
    local url="https://github.com/betterleaks/betterleaks/releases/download/v${BETTERLEAKS_VERSION}/${asset}"
    local want got work tmp_dest=""
    want="$(expected_sha256 "${os}_${arch}")"

    work="$(mktemp -d)"
    trap 'rm -rf "${work:-}" "${tmp_dest:-}"' EXIT

    log "fetching betterleaks v$BETTERLEAKS_VERSION ($os/$arch) -> $cached"
    curl -fsSL -o "$work/$asset" "$url" \
        || die "failed to download $url"

    got="$(sha256_file "$work/$asset")"
    if [ "$got" != "$want" ]; then
        die "SHA-256 mismatch for $asset (expected $want, got $got)"
    fi

    if [ "$ext" = "zip" ]; then
        if command -v unzip >/dev/null 2>&1; then
            unzip -q "$work/$asset" "$bin_name" -d "$work/out"
        elif command -v powershell.exe >/dev/null 2>&1; then
            powershell.exe -NoProfile -Command \
                "Expand-Archive -LiteralPath '$(cygpath -w "$work/$asset")' -DestinationPath '$(cygpath -w "$work/out")' -Force"
        else
            die "need unzip or powershell.exe to extract $asset"
        fi
    else
        mkdir -p "$work/out"
        tar -xzf "$work/$asset" -C "$work/out" "$bin_name"
    fi

    [ -f "$work/out/$bin_name" ] || die "$asset did not contain $bin_name"
    chmod +x "$work/out/$bin_name"

    mkdir -p "$cache_dir"
    tmp_dest="$cache_dir/.${bin_name}.$$.tmp"
    cp "$work/out/$bin_name" "$tmp_dest"
    chmod +x "$tmp_dest"
    mv -f "$tmp_dest" "$cached"
    tmp_dest=""
    rm -rf "$work"
    trap - EXIT

    is_betterleaks_v2 "$cached" || die "downloaded binary failed v2 version check"
    BETTERLEAKS="$cached"
}

run_bl() {
    BETTERLEAKS_VALIDATE=false BETTERLEAKS_ANALYZE=false "$BETTERLEAKS" "$@"
}

check_config() {
    (cd "$repo_root" && run_bl config check .betterleaks.toml)
}

scan_git() {
    local rev="${1:-}"
    local args=(git --include=commit-messages,merges --redact --config .betterleaks.toml)
    if [ -n "$rev" ]; then
        args+=(--revision "$rev")
    fi
    args+=(.)
    (cd "$repo_root" && run_bl "${args[@]}")
}

scan_working_tree() {
    (cd "$repo_root" && run_bl fs --redact --config .betterleaks.toml .)
}

scan_staged() {
    cd "$repo_root"
    if git diff --cached --name-only -- .betterleaks.toml | grep -qx '\.betterleaks\.toml'; then
        check_config
    fi
    git diff --cached --no-ext-diff --no-textconv --no-color \
        --src-prefix=a/ --dst-prefix=b/ \
        | run_bl stdin --git-diff --redact --config .betterleaks.toml
}

main() {
    local mode="git"
    local revision=""

    while [ $# -gt 0 ]; do
        case "$1" in
            -h | --help) usage 0 ;;
            --git) mode="git"; shift ;;
            --revision)
                [ $# -ge 2 ] || die "--revision requires a commit range (e.g. origin/master..HEAD)"
                mode="revision"
                revision="$2"
                shift 2
                ;;
            --staged) mode="staged"; shift ;;
            --working-tree | --fs) mode="working-tree"; shift ;;
            --all) mode="all"; shift ;;
            --check-config) mode="check-config"; shift ;;
            *) die "unknown option: $1 (try --help)" ;;
        esac
    done

    [ -f "$config" ] || die "missing config file: $config"
    ensure_betterleaks

    case "$mode" in
        check-config)
            check_config
            ;;
        git)
            check_config
            scan_git
            ;;
        revision)
            check_config
            scan_git "$revision"
            ;;
        working-tree)
            check_config
            scan_working_tree
            ;;
        all)
            check_config
            scan_git
            scan_working_tree
            ;;
        staged)
            scan_staged
            ;;
    esac
}

main "$@"
