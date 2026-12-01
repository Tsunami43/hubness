#!/bin/sh
# Install hubness: the `hubness` command (the hub with the web app inside, its management
# commands and the terminal UI). One build for every machine: one that only uses hubs
# elsewhere answers "n" to starting the hub (or passes --no-start).
#
#   curl -fsSL https://raw.githubusercontent.com/Tsunami43/hubness/main/install.sh | sh
#
# Options (or environment variables):
#   --version X           a release instead of the latest one             HUBNESS_VERSION=X
#   --dir DIR             where the binary goes (default ~/.local/bin)    HUBNESS_INSTALL_DIR=DIR
#   --from-source         build with cargo (and Node.js for the web app)  HUBNESS_FROM_SOURCE=1
#   --data-dir DIR        start the hub service with this data folder
#   --no-start            only install (--tui-only, from when there was a client build, too)
#   --uninstall           remove the binary and the service (data stays)
#
# Re-running it upgrades in place (so does `hubness update`). Pre-0.2 binaries (`hubcli`,
# `hubtui`) in the same folder are replaced, and a service running hubcli moves to hubness.
set -eu

REPO="Tsunami43/hubness"
PNPM_VERSION="11.29.0"
# Where releases live: $RELEASES/latest/download/VERSION and $RELEASES/download/v<version>/…
RELEASES="${HUBNESS_RELEASE_URL:-https://github.com/$REPO/releases}"
SOURCE_REPO="${HUBNESS_SOURCE_REPO:-https://github.com/$REPO}"
# The minisign key a release's SHA256SUMS is signed with (RELEASING.md). This script checks the
# signature only when minisign is installed: without it a download is checked against the
# checksum published next to it and nothing more. `hubness update` always checks the signature
# (the same key is built into the binary).
RELEASE_KEY="${HUBNESS_RELEASE_PUBKEY:-RWQ2A2s/FLFrSZ6Yve3Txl6ua8DSuOz2BtnqG+WzGZoUT2MKT50RsBHC}"
# tests swap systemctl for a fake (the hubness binary honors the same variable), and minisign
# The first release with a signed SHA256SUMS (FIRST_SIGNED in crates/core/src/version.rs): from
# it on a release without its signature is not installed when minisign is here to check it.
FIRST_SIGNED="0.5.0"
SYSTEMCTL="${HUBNESS_SYSTEMCTL:-systemctl}"
MINISIGN="${HUBNESS_MINISIGN:-minisign}"

INSTALL_DIR="${HUBNESS_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${HUBNESS_VERSION:-}"
FROM_SOURCE="${HUBNESS_FROM_SOURCE:-0}"
DATA_DIR=""
START=auto
ACTION=install

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  B=$(printf '\033[1m') D=$(printf '\033[2m') R=$(printf '\033[31m') G=$(printf '\033[32m') Y=$(printf '\033[33m') N=$(printf '\033[0m')
else
  B="" D="" R="" G="" Y="" N=""
fi

say() { printf '%s\n' "$*"; }
step() { printf '%s›%s %s\n' "$B" "$N" "$*"; }
ok() { printf '%s✓%s %s\n' "$G" "$N" "$*"; }
warn() { printf '%s!%s %s\n' "$Y" "$N" "$*" >&2; }
die() {
  printf '%serror:%s %s\n' "$R" "$N" "$*" >&2
  exit 1
}
have() { command -v "$1" >/dev/null 2>&1; }

usage() {
  cat <<USAGE
Install hubness: the hubness command (hub with the web app inside, terminal UI, updates).

  curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | sh -s -- [options]

  --version X     a release instead of the latest one
  --dir DIR       where the binary goes (default ~/.local/bin)
  --from-source   build with cargo (also needs Node.js 24+ for the web app)
  --data-dir DIR  where the hub keeps its data; starts the service without asking
  --no-start      only install; don't offer to start the hub (to use hubs elsewhere)
  --uninstall     remove the binary and the service (data stays)

Environment: HUBNESS_VERSION, HUBNESS_INSTALL_DIR, HUBNESS_FROM_SOURCE=1
(with HUBNESS_SOURCE_REF=<branch> to build another branch).
USAGE
}

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --tui-only)
        # there is one build now (it has the TUI); for a hub elsewhere it just isn't started
        warn "--tui-only is gone: hubness is one build with the TUI; installing it without starting a hub"
        START=no
        ;;
      --from-source) FROM_SOURCE=1 ;;
      --uninstall) ACTION=uninstall ;;
      --version)
        [ $# -ge 2 ] || die "--version needs a value, e.g. --version 0.2.0"
        VERSION="$2"
        shift
        ;;
      --version=*) VERSION="${1#*=}" ;;
      --dir)
        [ $# -ge 2 ] || die "--dir needs a folder"
        INSTALL_DIR="$2"
        shift
        ;;
      --dir=*) INSTALL_DIR="${1#*=}" ;;
      --data-dir)
        [ $# -ge 2 ] || die "--data-dir needs a folder"
        DATA_DIR="$2"
        START=yes
        shift
        ;;
      --data-dir=*)
        DATA_DIR="${1#*=}"
        START=yes
        ;;
      --no-start) START=no ;;
      -h | --help)
        usage
        exit 0
        ;;
      *) die "unknown option: $1 (see --help)" ;;
    esac
    shift
  done
  VERSION="${VERSION#v}"
  check_version
  if [ "${HUBNESS_TUI_ONLY:-0}" = 1 ]; then START=no; fi
}

# A version goes into URLs and file names: digits, letters, dots, dashes and a plus only.
check_version() {
  case "$VERSION" in
    *[!0-9A-Za-z.+-]*) die "not a version: $VERSION (e.g. 0.5.0)" ;;
  esac
}

# signed_release VERSION: is it FIRST_SIGNED or newer (a pre-release of FIRST_SIGNED came before it)?
signed_release() {
  awk -v v="$1" -v first="$FIRST_SIGNED" 'BEGIN {
    pre = (v ~ /-/)
    sub(/[-+].*/, "", v)
    if (split(v, a, ".") != 3 || split(first, b, ".") != 3) exit 1
    for (i = 1; i <= 3; i++) {
      if (a[i] !~ /^[0-9]+$/) exit 1
      if (a[i] + 0 != b[i] + 0) exit !(a[i] + 0 > b[i] + 0)
    }
    exit pre
  }'
}

# ---------------------------------------------------------------- downloads

# fetch URL FILE: download to a file (curl, else wget).
fetch() {
  if have curl; then
    curl -fsSL --retry 2 -o "$2" "$1"
  elif have wget; then
    wget -q -O "$2" "$1"
  else
    die "neither curl nor wget found"
  fi
}

sha256_of() {
  if have sha256sum; then
    sha256sum "$1" | cut -d' ' -f1
  elif have shasum; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    die "no sha256sum or shasum to verify the download"
  fi
}

# Releases are built for Linux x86_64 and Apple silicon Macs; others build from source.
target_triple() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os/$arch" in
    Linux/x86_64 | Linux/amd64) say "x86_64-unknown-linux-gnu" ;;
    Darwin/arm64 | Darwin/aarch64) say "aarch64-apple-darwin" ;;
    *) die "no ready-made build for $os on $arch (releases cover Linux x86_64 and Apple silicon Macs).
  Build it here instead: curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | sh -s -- --from-source" ;;
  esac
}

# check_release DIR_URL FILE: $TMP/FILE matches its line of the release's SHA256SUMS, and
# SHA256SUMS carries the release signature — checked only when minisign is installed. Releases
# before FIRST_SIGNED have no signature; a later one without it is refused (with minisign).
check_release() {
  fetch "$1/SHA256SUMS" "$TMP/SHA256SUMS" || die "can't download the checksums $1/SHA256SUMS"
  if ! have "$MINISIGN"; then
    warn "minisign is not installed: the release signature is NOT checked. The download is only compared"
    warn "with the checksum published next to it, which proves it arrived intact, not who made it."
    warn "To check it: install minisign and run this again (or run: hubness update, which always checks)."
  elif fetch "$1/SHA256SUMS.minisig" "$TMP/SHA256SUMS.minisig" 2>/dev/null; then
    "$MINISIGN" -V -q -P "$RELEASE_KEY" -m "$TMP/SHA256SUMS" -x "$TMP/SHA256SUMS.minisig" >/dev/null 2>&1 ||
      die "the signature of SHA256SUMS doesn't match the hubness release key: not installing"
    ok "signature verified"
  elif signed_release "$VERSION"; then
    die "hubness $VERSION has no signature ($1/SHA256SUMS.minisig): releases from $FIRST_SIGNED on are signed, not installing"
  else
    warn "hubness $VERSION is not signed (a release made before $FIRST_SIGNED): only its checksum is checked"
  fi
  want=$(awk -v f="$2" '$2 == f || $2 == "*" f { print $1; exit }' "$TMP/SHA256SUMS")
  [ -n "$want" ] || die "$2 is not listed in SHA256SUMS"
  got=$(sha256_of "$TMP/$2")
  [ "$want" = "$got" ] || die "checksum mismatch for $2 (expected $want, got $got)"
  ok "checksum verified"
}

install_release() {
  target=$(target_triple)
  if [ -z "$VERSION" ]; then
    step "Looking for the latest release"
    fetch "$RELEASES/latest/download/VERSION" "$TMP/VERSION" 2>/dev/null ||
      die "no hubness release is published yet. Build it from source instead:
  curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | sh -s -- --from-source"
    VERSION=$(tr -d ' \r\n' <"$TMP/VERSION")
    VERSION="${VERSION#v}"
    [ -n "$VERSION" ] || die "the release has an empty VERSION file"
    check_version
  fi
  # "-full": the name from when there was also a client build
  name="hubness-$VERSION-$target-full"
  url="$RELEASES/download/v$VERSION/$name.tar.gz"
  step "Downloading hubness $VERSION for $target"
  fetch "$url" "$TMP/$name.tar.gz" || die "can't download $url
  (is $VERSION a released version? Or try --from-source)"
  check_release "$RELEASES/download/v$VERSION" "$name.tar.gz"
  tar -xzf "$TMP/$name.tar.gz" -C "$TMP"
  BUILT="$TMP/$name"
}

install_source() {
  have cargo || die "--from-source needs Rust (cargo): https://rustup.rs"
  have git || die "--from-source needs git"
  ref="${HUBNESS_SOURCE_REF:-main}"
  [ -z "$VERSION" ] || ref="v$VERSION"
  step "Fetching the source ($SOURCE_REPO, $ref)"
  git clone -q --depth 1 --branch "$ref" "$SOURCE_REPO" "$TMP/src" || die "can't clone $SOURCE_REPO at $ref"
  BUILT="$TMP/root/bin"
  have node || die "hubness embeds the web app, which needs Node.js 24+ to build"
  have npx || die "npx (from Node.js) is needed to run pnpm"
  step "Building the web app (pnpm $PNPM_VERSION via npx)"
  (cd "$TMP/src" && npx -y "pnpm@$PNPM_VERSION" install --frozen-lockfile --silent &&
    npx -y "pnpm@$PNPM_VERSION" --filter @hubness/web run build >/dev/null) || die "the web build failed"
  step "Building hubness (cargo release; this takes a few minutes)"
  cargo install --quiet --locked --features embed-web --root "$TMP/root" --path "$TMP/src/crates/hubness" || die "cargo failed to build hubness"
}

# ---------------------------------------------------------------- install / uninstall

do_install() {
  upgraded=0
  if [ -x "$INSTALL_DIR/hubness" ]; then upgraded=1; fi
  check_old
  if [ "$FROM_SOURCE" = 1 ]; then install_source; else install_release; fi
  mkdir -p "$INSTALL_DIR"
  [ -f "$BUILT/hubness" ] || die "hubness is missing from the build"
  # copy then rename: a running hub keeps its old file
  cp "$BUILT/hubness" "$INSTALL_DIR/.hubness.new"
  chmod 755 "$INSTALL_DIR/.hubness.new"
  mv -f "$INSTALL_DIR/.hubness.new" "$INSTALL_DIR/hubness"
  ok "installed $INSTALL_DIR/hubness ($("$INSTALL_DIR/hubness" --version | head -n 1))"
  migrate_old
  case ":$PATH:" in
    *":$INSTALL_DIR:"*) on_path=1 ;;
    *) on_path=0 ;;
  esac
  say ""
  if [ "$on_path" = 0 ]; then
    warn "$INSTALL_DIR is not on your PATH. Add it to your shell profile:"
    say "    export PATH=\"$INSTALL_DIR:\$PATH\""
    say ""
  else
    found=$(command -v hubness 2>/dev/null || true)
    if [ -n "$found" ] && [ "$found" != "$INSTALL_DIR/hubness" ]; then
      warn "another hubness comes first on your PATH: $found (remove it, or put $INSTALL_DIR before it)"
      say ""
    fi
  fi
  if [ "$MIGRATED" = 1 ]; then
    :
  elif [ "$upgraded" = 1 ]; then
    if service_active; then
      step "Restarting the hub service on the new binary"
      "$INSTALL_DIR/hubness" server restart </dev/null || warn "the restart failed: run hubness server restart"
    else
      say "${B}Upgraded.${N} Later upgrades: ${B}hubness update${N}"
    fi
  elif ! setup_hub; then
    say "${B}Next:${N}"
    say "  hubness server start        ${D}run the hub in the background (http://127.0.0.1:8787)${N}"
    say "  hubness user add <name>     ${D}the hub's account (or create it at the first visit)${N}"
    say "  hubness tui                 ${D}terminal UI, for this hub or one elsewhere (or: hubness webapp)${N}"
  fi
}

unit_file() { say "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/hubness.service"; }

have_systemd() { have "$SYSTEMCTL" && "$SYSTEMCTL" --user show-environment >/dev/null 2>&1; }

service_active() { have_systemd && [ "$("$SYSTEMCTL" --user is-active hubness.service 2>/dev/null)" = active ]; }

# Before installing: is there a pre-0.2 install (hubcli, hubtui) whose service runs hubcli?
check_old() {
  OLD_SERVICE=0
  OLD_ACTIVE=0
  MIGRATED=0
  if [ -f "$(unit_file)" ] && grep -q 'hubcli' "$(unit_file)"; then
    OLD_SERVICE=1
    if service_active; then OLD_ACTIVE=1; fi
  fi
}

# After installing: remove hubcli/hubtui and move a hubcli service over to hubness.
migrate_old() {
  for b in hubcli hubtui; do
    [ -e "$INSTALL_DIR/$b" ] || continue
    rm -f "${INSTALL_DIR:?}/${b:?}"
    ok "removed the old $INSTALL_DIR/$b (hubness replaces it)"
  done
  [ "$OLD_SERVICE" = 1 ] || return 0
  MIGRATED=1
  if [ "$OLD_ACTIVE" = 1 ]; then
    step "Moving the running hub service from hubcli to hubness"
    if "$INSTALL_DIR/hubness" server start </dev/null; then
      ok "the service now runs $INSTALL_DIR/hubness"
    else
      warn "the service didn't start: run hubness server start"
    fi
  else
    say ""
    say "The hub service still points at hubcli; switch it to hubness (it starts it):"
    say "  hubness server start"
  fi
}

# A terminal to ask on: under `curl | sh` stdin is the script itself.
has_tty() { [ -r /dev/tty ] && (: </dev/tty) 2>/dev/null; }

# ask QUESTION DEFAULT: read an answer from the terminal into $answer.
ask() {
  printf '%s %s[%s]%s ' "$1" "$D" "$2" "$N" >/dev/tty
  read -r answer </dev/tty || answer=""
  [ -n "$answer" ] || answer="$2"
}

# First install: start the hub as a service (asking where its data goes) and offer an
# account. Returns 1 when it didn't start the hub (the caller prints the next steps).
setup_hub() {
  [ "$START" != no ] || return 1
  have_systemd || return 1
  hub="$INSTALL_DIR/hubness"
  if [ -z "$DATA_DIR" ]; then
    has_tty || return 1 # no terminal (CI, provisioning): pass --data-dir to start
    say ""
    ask "Run a hub on this machine (a background service)? No: only use hubs elsewhere (hubness tui)" "Y/n"
    case "$answer" in [nN]*) return 1 ;; esac
    # shellcheck disable=SC2088 # shown to the user as typed; expanded just below
    ask "Where should the hub keep its data (database, logs, keys)?" "~/.local/share/hubness"
    DATA_DIR="$answer"
  fi
  # shellcheck disable=SC2088 # matching a literal ~ the user typed
  case "$DATA_DIR" in
    "~") DATA_DIR="$HOME" ;;
    "~/"*) DATA_DIR="$HOME/${DATA_DIR#"~/"}" ;;
  esac
  step "Starting the hub (data: $DATA_DIR)"
  "$hub" server start --data-dir "$DATA_DIR" </dev/null || return 1
  # `user show` prints the account on stdout, and nothing there when the hub has none
  if has_tty && [ -z "$("$hub" user show 2>/dev/null)" ]; then
    ask "Create an account now? Username, empty to skip" ""
    if [ -n "$answer" ]; then
      "$hub" user add "$answer" </dev/tty || warn "no account created: run hubness user add $answer"
    fi
  fi
  say ""
  say "${B}Ready.${N} Open $("$hub" webapp --print) (${B}hubness webapp${N}) or run ${B}hubness tui${N}."
  say "  hubness server status | logs -f | config   ${D}manage it later${N}"
  say "  hubness update                             ${D}upgrade to a new release${N}"
  return 0
}

do_uninstall() {
  # hubness (or a pre-0.2 hubcli) removes the service; an old client build has none
  for b in hubness hubcli; do
    if [ -x "$INSTALL_DIR/$b" ] && "$INSTALL_DIR/$b" server uninstall </dev/null 2>/dev/null; then break; fi
  done
  for b in hubness hubcli hubtui; do
    if [ -e "$INSTALL_DIR/$b" ]; then
      rm -f "${INSTALL_DIR:?}/${b:?}"
      ok "removed $INSTALL_DIR/$b"
    fi
  done
  say "Your data and settings stay (~/.local/share/hubness, ~/.config/hubness); delete them by hand if you want."
}

main() {
  parse_args "$@"
  if [ "$ACTION" = uninstall ]; then
    do_uninstall
    return
  fi
  TMP=$(mktemp -d 2>/dev/null || mktemp -d -t hubness)
  trap 'rm -rf "$TMP"' EXIT
  trap 'exit 130' INT TERM
  do_install
}

main "$@"
