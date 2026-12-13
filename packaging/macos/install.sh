#!/usr/bin/env bash
set -euo pipefail

LABEL="io.github.zfgf11.safeeyes_rs"
DEFAULT_REPO="https://github.com/zfgf11/safeeyes-rs.git"
DEFAULT_BRANCH="main"
PLIST_PATH="$HOME/Library/LaunchAgents/${LABEL}.plist"
LOG_PATH="$HOME/Library/Logs/safeeyes-rs.log"
APP_DIR="$HOME/Applications/SafeEyes.app"
APP_BIN="${APP_DIR}/Contents/MacOS/safeeyes-rs"
APP_INFO_PLIST="${APP_DIR}/Contents/Info.plist"

INSTALL_SERVICE=1
UNINSTALL=0

usage() {
    cat <<'EOF'
Install or uninstall safeeyes-rs on macOS (binary + LaunchAgent service).

Usage:
  ./packaging/macos/install.sh [OPTIONS]
  curl -fsSL https://raw.githubusercontent.com/zfgf11/safeeyes-rs/main/packaging/macos/install.sh | bash

Options:
  --no-service    Install the binary via Cargo without registering the LaunchAgent
  --uninstall     Stop and remove the LaunchAgent and uninstall the Cargo binary
  -h, --help      Show this help message

Environment overrides (when installing remotely):
  SAFEEYES_REPO   Git URL to install from (default: https://github.com/zfgf11/safeeyes-rs.git)
  SAFEEYES_BRANCH Git branch to install from (default: main)
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-service)
            INSTALL_SERVICE=0
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "Error: this installer is for macOS (Darwin) only." >&2
    exit 1
fi

for dir in \
    "${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin" \
    "/opt/homebrew/opt/rustup/bin" \
    "/opt/homebrew/bin" \
    "/usr/local/bin"; do
    if [[ -d "$dir" ]] && [[ ":${PATH}:" != *":${dir}:"* ]]; then
        PATH="${dir}:${PATH}"
    fi
done
export PATH

BIN_DIR="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin"
BIN_PATH="${BIN_DIR}/safeeyes-rs"

if [[ "$UNINSTALL" -eq 1 ]]; then
    DOMAIN="gui/$(id -u)"
    SERVICE="${DOMAIN}/${LABEL}"
    launchctl bootout "$SERVICE" 2>/dev/null || launchctl bootout "$DOMAIN" "$PLIST_PATH" 2>/dev/null || true
    rm -f "$PLIST_PATH"

    if command -v cargo >/dev/null 2>&1; then
        cargo uninstall safeeyes-rs 2>/dev/null || true
    fi
    if [[ -e "$BIN_PATH" ]]; then
        rm -f "$BIN_PATH"
    fi
    rm -rf "$APP_DIR"

    echo "Uninstalled safeeyes-rs, removed $APP_DIR, and removed LaunchAgent ($PLIST_PATH)."
    echo "Preserved user configuration ($HOME/.config/safeeyes-rs) and logs ($LOG_PATH)."
    exit 0
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: 'cargo' was not found in PATH." >&2
    echo "Install Rust first via Homebrew ('brew install rust') or rustup (https://rustup.rs)." >&2
    exit 1
fi

is_safeeyes_repo() {
    local dir="$1"
    [[ -f "$dir/Cargo.toml" ]] && grep -Eq '^name[[:space:]]*=[[:space:]]*"safeeyes-rs"' "$dir/Cargo.toml"
}

LOCAL_REPO=""
SCRIPT_SRC="${BASH_SOURCE[0]:-}"
if [[ -n "$SCRIPT_SRC" ]] && [[ -f "$SCRIPT_SRC" ]]; then
    SCRIPT_DIR="$(cd "$(dirname "$SCRIPT_SRC")" && pwd)"
    CANDIDATE="$(cd "$SCRIPT_DIR/../.." 2>/dev/null && pwd || true)"
    if [[ -n "$CANDIDATE" ]] && is_safeeyes_repo "$CANDIDATE"; then
        LOCAL_REPO="$CANDIDATE"
    fi
fi

if [[ -z "$LOCAL_REPO" ]] && is_safeeyes_repo "$PWD"; then
    LOCAL_REPO="$PWD"
fi

if [[ -n "$LOCAL_REPO" ]]; then
    echo "Building and installing safeeyes-rs from local repository: $LOCAL_REPO"
    cargo install --locked --force --path "$LOCAL_REPO"
else
    REPO_URL="${SAFEEYES_REPO:-$DEFAULT_REPO}"
    BRANCH="${SAFEEYES_BRANCH:-$DEFAULT_BRANCH}"
    echo "Building and installing safeeyes-rs from $REPO_URL (branch: $BRANCH)..."
    cargo install --locked --force --git "$REPO_URL" --branch "$BRANCH"
fi

if [[ ! -x "$BIN_PATH" ]]; then
    FOUND_BIN="$(command -v safeeyes-rs || true)"
    if [[ -n "$FOUND_BIN" ]] && [[ -x "$FOUND_BIN" ]]; then
        BIN_PATH="$FOUND_BIN"
    else
        echo "Error: safeeyes-rs binary not found at $BIN_PATH after installation." >&2
        exit 1
    fi
fi

VERSION_OUT="$("$BIN_PATH" --version)"
APP_VERSION="${VERSION_OUT##* }"
echo "Installed: $VERSION_OUT ($BIN_PATH)"

xml_escape() {
    local s="$1"
    s="${s//&/&amp;}"
    s="${s//</&lt;}"
    s="${s//>/&gt;}"
    printf '%s' "$s"
}

# Install a lightweight .app bundle on the internal SSD so Spotlight indexes SafeEyes
# and LaunchAgent never fails at login if CARGO_HOME lives on an external volume.
mkdir -p "${APP_DIR}/Contents/MacOS"
install -m 755 "$BIN_PATH" "$APP_BIN"

cat > "$APP_INFO_PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>SafeEyes</string>
    <key>CFBundleExecutable</key>
    <string>safeeyes-rs</string>
    <key>CFBundleIdentifier</key>
    <string>${LABEL}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>SafeEyes</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$(xml_escape "$APP_VERSION")</string>
    <key>CFBundleVersion</key>
    <string>$(xml_escape "$APP_VERSION")</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

/usr/bin/plutil -lint "$APP_INFO_PLIST" >/dev/null
touch "$APP_DIR"
echo "App bundle: $APP_DIR"

if [[ "$INSTALL_SERVICE" -eq 0 ]]; then
    echo "Skipping LaunchAgent setup (--no-service)."
    exit 0
fi

mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"

ESCAPED_BIN="$(xml_escape "$APP_BIN")"
ESCAPED_LOG="$(xml_escape "$LOG_PATH")"

cat > "$PLIST_PATH" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>${ESCAPED_BIN}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>${ESCAPED_LOG}</string>
    <key>StandardErrorPath</key>
    <string>${ESCAPED_LOG}</string>
</dict>
</plist>
EOF

/usr/bin/plutil -lint "$PLIST_PATH" >/dev/null

DOMAIN="gui/$(id -u)"
SERVICE="${DOMAIN}/${LABEL}"
launchctl bootout "$SERVICE" 2>/dev/null || launchctl bootout "$DOMAIN" "$PLIST_PATH" 2>/dev/null || true
launchctl bootstrap "$DOMAIN" "$PLIST_PATH"
launchctl enable "$SERVICE" 2>/dev/null || true
launchctl kickstart -k "$SERVICE"

if [[ -n "$SCRIPT_SRC" ]] && [[ -f "$SCRIPT_SRC" ]]; then
    UNINSTALL_HINT="$0 --uninstall"
else
    UNINSTALL_HINT="curl -fsSL https://raw.githubusercontent.com/zfgf11/safeeyes-rs/${DEFAULT_BRANCH}/packaging/macos/install.sh | bash -s -- --uninstall"
fi

echo ""
echo "safeeyes-rs LaunchAgent is running and enabled at login."
echo "  Plist:     $PLIST_PATH"
echo "  Logs:      $LOG_PATH"
echo "  Restart:   launchctl kickstart -k $SERVICE"
echo "  Stop:      launchctl bootout $SERVICE"
echo "  Uninstall: $UNINSTALL_HINT"
