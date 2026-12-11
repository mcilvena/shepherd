#!/bin/sh
set -eu

REPO="${SHEPHERD_REPO:-mcilvena/shepherd}"
VERSION="${SHEPHERD_VERSION:-latest}"
INSTALL_DIR="${SHEPHERD_INSTALL_DIR:-$HOME/.local/bin}"

say() {
    printf '%s\n' "$*"
}

err() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1
}

fetch() {
    url="$1"
    dest="$2"
    if need_cmd curl; then
        curl -fsSL "$url" -o "$dest"
    elif need_cmd wget; then
        wget -qO "$dest" "$url"
    else
        err "curl or wget is required to download shepherd"
    fi
}

fetch_stdout() {
    url="$1"
    if need_cmd curl; then
        curl -fsSL "$url"
    elif need_cmd wget; then
        wget -qO- "$url"
    else
        err "curl or wget is required to download shepherd"
    fi
}

resolve_latest_tag() {
    if need_cmd curl; then
        effective_url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")
        tag="${effective_url##*/}"
    else
        json=$(fetch_stdout "https://api.github.com/repos/${REPO}/releases/latest")
        tag=$(printf '%s' "$json" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)
    fi

    if [ -z "$tag" ] || [ "$tag" = "latest" ]; then
        err "could not resolve latest release tag for ${REPO} (no releases published yet?)"
    fi
    printf '%s' "$tag"
}

detect_target() {
    os_raw=$(uname -s)
    arch_raw=$(uname -m)

    case "$arch_raw" in
        x86_64|amd64) arch="x86_64" ;;
        arm64|aarch64) arch="aarch64" ;;
        *) err "unsupported architecture: ${arch_raw}" ;;
    esac

    case "$os_raw" in
        Linux)
            target="${arch}-unknown-linux-gnu"
            ext="tar.gz"
            bin_name="shepherd"
            if [ "$arch" = "aarch64" ]; then
                err "prebuilt binaries for aarch64 Linux are not published yet; install with: cargo install --git https://github.com/${REPO}"
            fi
            ;;
        Darwin)
            target="${arch}-apple-darwin"
            ext="tar.gz"
            bin_name="shepherd"
            ;;
        MINGW*|MSYS*|CYGWIN*)
            if [ "$arch" != "x86_64" ]; then
                err "prebuilt Windows binaries are only published for x86_64; install with: cargo install --git https://github.com/${REPO}"
            fi
            target="x86_64-pc-windows-msvc"
            ext="zip"
            bin_name="shepherd.exe"
            ;;
        *)
            err "unsupported operating system: ${os_raw}"
            ;;
    esac
}

verify_sha256() {
    file="$1"
    sums_file="$2"
    expected=$(tr -d '\r' < "$sums_file" | awk '{print $1; exit}')
    [ -n "$expected" ] || err "invalid checksum file: ${sums_file}"

    if need_cmd sha256sum; then
        actual=$(sha256sum "$file" | awk '{print $1}')
    elif need_cmd shasum; then
        actual=$(shasum -a 256 "$file" | awk '{print $1}')
    elif need_cmd openssl; then
        actual=$(openssl dgst -sha256 "$file" | awk '{print $NF}')
    else
        err "sha256sum, shasum, or openssl is required to verify download checksum"
    fi

    if [ "$actual" != "$expected" ]; then
        err "checksum mismatch for ${file}: expected ${expected}, got ${actual}"
    fi
}

extract_archive() {
    archive="$1"
    dest_dir="$2"

    case "$ext" in
        tar.gz)
            need_cmd tar || err "tar is required to extract ${archive}"
            tar -xzf "$archive" -C "$dest_dir"
            ;;
        zip)
            if need_cmd unzip; then
                unzip -q "$archive" -d "$dest_dir"
            elif need_cmd powershell.exe; then
                win_archive=$(cygpath -w "$archive" 2>/dev/null || printf '%s' "$archive")
                win_dest=$(cygpath -w "$dest_dir" 2>/dev/null || printf '%s' "$dest_dir")
                powershell.exe -NoProfile -Command "Expand-Archive -Path '$win_archive' -DestinationPath '$win_dest' -Force"
            else
                err "unzip or powershell.exe is required to extract ${archive}"
            fi
            ;;
    esac
}

main() {
    detect_target

    if [ "$VERSION" = "latest" ]; then
        VERSION=$(resolve_latest_tag)
    fi

    archive_name="shepherd-${VERSION}-${target}.${ext}"
    base_url="https://github.com/${REPO}/releases/download/${VERSION}"

    tmp_dir=$(mktemp -d 2>/dev/null || mktemp -d -t shepherd)
    trap 'rm -rf "$tmp_dir"' EXIT INT TERM

    say "Downloading shepherd ${VERSION} (${target})..."
    fetch "${base_url}/${archive_name}" "${tmp_dir}/${archive_name}"
    fetch "${base_url}/${archive_name}.sha256" "${tmp_dir}/${archive_name}.sha256"

    verify_sha256 "${tmp_dir}/${archive_name}" "${tmp_dir}/${archive_name}.sha256"

    extract_dir="${tmp_dir}/extract"
    mkdir -p "$extract_dir"
    extract_archive "${tmp_dir}/${archive_name}" "$extract_dir"

    [ -f "${extract_dir}/${bin_name}" ] || err "expected binary '${bin_name}' not found in archive"

    mkdir -p "$INSTALL_DIR"
    cp "${extract_dir}/${bin_name}" "${INSTALL_DIR}/${bin_name}"
    chmod 0755 "${INSTALL_DIR}/${bin_name}"

    say "Installed shepherd to ${INSTALL_DIR}/${bin_name}"

    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            say ""
            say "Note: ${INSTALL_DIR} is not on your PATH."
            say "Add it to your shell profile, e.g.:"
            say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
            ;;
    esac
}

main "$@"
