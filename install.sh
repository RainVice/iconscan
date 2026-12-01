#!/usr/bin/env sh
set -eu

REPO="RainVice/iconscan"
VERSION="${ICS_VERSION:-}"
BIN_DIR="${ICS_BIN_DIR:-${HOME}/.local/bin}"
DATA_DIR="${ICS_DATA_DIR:-${HOME}/.local/share/ics}"
DOWNLOAD_BASE="${ICS_DOWNLOAD_BASE:-https://github.com/${REPO}/releases/download}"
UNINSTALL="${ICS_UNINSTALL:-0}"

usage() {
  cat <<'EOF'
iconscan (ics) installer for macOS (Apple Silicon) and Linux (x86_64)

Usage:
  curl -fsSL https://raw.githubusercontent.com/RainVice/iconscan/main/install.sh | sh
  curl -fsSL https://raw.githubusercontent.com/RainVice/iconscan/main/install.sh | sh -s -- [options]

Options:
  --version <TAG>        Install a specific release tag (e.g. v0.1.0)
  --bin-dir <DIR>        Binary install directory (default: ~/.local/bin)
  --data-dir <DIR>       Skill/README directory (default: ~/.local/share/ics)
  --uninstall            Remove installed binary, data directory, and temp cache
  -h, --help             Show this help message

Environment variables:
  ICS_VERSION, ICS_BIN_DIR, ICS_DATA_DIR, ICS_DOWNLOAD_BASE, ICS_UNINSTALL
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      shift
      VERSION="${1:-}"
      ;;
    --bin-dir)
      shift
      BIN_DIR="${1:-}"
      ;;
    --data-dir)
      shift
      DATA_DIR="${1:-}"
      ;;
    --uninstall)
      UNINSTALL="1"
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

if [ "${UNINSTALL}" = "1" ] || [ "${UNINSTALL}" = "true" ] || [ "${UNINSTALL}" = "yes" ]; then
  if [ -f "${BIN_DIR}/ics" ]; then
    rm -f "${BIN_DIR}/ics"
    echo "Removed binary: ${BIN_DIR}/ics"
  fi
  if [ -d "${DATA_DIR}" ]; then
    rm -rf "${DATA_DIR}"
    echo "Removed data directory: ${DATA_DIR}"
  fi
  TMP_CACHE="${TMPDIR:-/tmp}/ics-cache"
  if [ -d "${TMP_CACHE}" ]; then
    rm -rf "${TMP_CACHE}"
    echo "Removed temporary cache: ${TMP_CACHE}"
  fi
  echo "iconscan (ics) uninstalled."
  exit 0
fi

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}" in
  Darwin)
    case "${ARCH}" in
      arm64|aarch64) ASSET_SUFFIX="macos-arm64" ;;
      *)
        echo "Unsupported macOS architecture '${ARCH}'. Only Apple Silicon (arm64) prebuilt binaries are provided." >&2
        exit 1
        ;;
    esac
    ;;
  Linux)
    case "${ARCH}" in
      x86_64|amd64) ASSET_SUFFIX="linux-x86_64" ;;
      *)
        echo "Unsupported Linux architecture '${ARCH}'. Only x86_64 prebuilt binaries are provided." >&2
        exit 1
        ;;
    esac
    ;;
  *)
    echo "Unsupported operating system '${OS}'. Use install.ps1 on Windows." >&2
    exit 1
    ;;
esac

fetch_text() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -H "User-Agent: iconscan-installer" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO- --header="User-Agent: iconscan-installer" "$1"
  else
    echo "Error: curl or wget is required." >&2
    exit 1
  fi
}

download_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -H "User-Agent: iconscan-installer" "$url" -o "$dest"
  elif command -v wget >/dev/null 2>&1; then
    wget -q --header="User-Agent: iconscan-installer" "$url" -O "$dest"
  else
    echo "Error: curl or wget is required." >&2
    exit 1
  fi
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "Error: sha256sum or shasum is required for checksum verification." >&2
    exit 1
  fi
}

if [ -z "${VERSION}" ]; then
  echo "Fetching latest release version from GitHub (${REPO})..."
  VERSION="$(fetch_text "https://api.github.com/repos/${REPO}/releases/latest" \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    | head -n 1)"
  if [ -z "${VERSION}" ]; then
    echo "Failed to resolve latest release tag from GitHub." >&2
    exit 1
  fi
else
  case "${VERSION}" in
    v*) ;;
    *) VERSION="v${VERSION}" ;;
  esac
fi

DOWNLOAD_BASE="${DOWNLOAD_BASE%/}"
ARCHIVE_NAME="ics-${VERSION}-${ASSET_SUFFIX}.tar.gz"
ARCHIVE_URL="${DOWNLOAD_BASE}/${VERSION}/${ARCHIVE_NAME}"
SUMS_URL="${DOWNLOAD_BASE}/${VERSION}/SHA256SUMS.txt"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ics-install.XXXXXX")"
trap 'rm -rf "${TMP_DIR}"' EXIT INT TERM

echo "Downloading ${ARCHIVE_URL}..."
download_file "${ARCHIVE_URL}" "${TMP_DIR}/${ARCHIVE_NAME}"

echo "Verifying SHA-256 checksum..."
download_file "${SUMS_URL}" "${TMP_DIR}/SHA256SUMS.txt"
EXPECTED_HASH="$(awk -v name="${ARCHIVE_NAME}" '{
  file=$2; sub(/^\*/, "", file);
  if (file == name) { print tolower($1); exit }
}' "${TMP_DIR}/SHA256SUMS.txt")"

if [ -z "${EXPECTED_HASH}" ]; then
  echo "Checksum entry for '${ARCHIVE_NAME}' not found in SHA256SUMS.txt." >&2
  exit 1
fi

ACTUAL_HASH="$(sha256_file "${TMP_DIR}/${ARCHIVE_NAME}" | tr '[:upper:]' '[:lower:]')"
if [ "${ACTUAL_HASH}" != "${EXPECTED_HASH}" ]; then
  echo "SHA-256 checksum mismatch for ${ARCHIVE_NAME} (expected ${EXPECTED_HASH}, got ${ACTUAL_HASH})." >&2
  exit 1
fi

mkdir -p "${TMP_DIR}/extract"
tar -xzf "${TMP_DIR}/${ARCHIVE_NAME}" -C "${TMP_DIR}/extract"

if [ ! -f "${TMP_DIR}/extract/ics" ]; then
  echo "Archive did not contain ics binary." >&2
  exit 1
fi

mkdir -p "${BIN_DIR}" "${DATA_DIR}/skill/image-similarity-search"
cp "${TMP_DIR}/extract/ics" "${BIN_DIR}/ics"
chmod +x "${BIN_DIR}/ics"

if [ -f "${TMP_DIR}/extract/README.md" ]; then
  cp "${TMP_DIR}/extract/README.md" "${DATA_DIR}/README.md"
fi
if [ -f "${TMP_DIR}/extract/skill/image-similarity-search/SKILL.md" ]; then
  cp "${TMP_DIR}/extract/skill/image-similarity-search/SKILL.md" \
    "${DATA_DIR}/skill/image-similarity-search/SKILL.md"
fi

INSTALLED_VER="$("${BIN_DIR}/ics" --version)"
echo ""
echo "Installed ${INSTALLED_VER} successfully!"
echo "  Binary: ${BIN_DIR}/ics"
echo "  Skill:  ${DATA_DIR}/skill/image-similarity-search/SKILL.md"
echo "  Cache:  ${TMPDIR:-/tmp}/ics-cache (default, override with ICS_CACHE_DIR or --cache-dir)"

case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    echo ""
    echo "Note: '${BIN_DIR}' is not in your PATH. Add it to your shell profile:"
    echo "  export PATH=\"${BIN_DIR}:\$PATH\""
    ;;
esac
