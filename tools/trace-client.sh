#!/usr/bin/env bash
# Starts the trace client of javaFSM. Downloads it if it is missing.
#
# Usage: trace-client.sh [address]
#   e.g. trace-client.sh 127.0.0.1:4711

set -eu

# For a newer version, change the version and the checksum here and in "trace-client.ps1".
VERSION=1.0.0
SHA256=f6a82e452cc081b7cff967826523d1ceb3310940c1b110051c73f2f96e03b1fc

URL="https://github.com/BWeng20/javaFSM/releases/download/v$VERSION/fsm-trace-client.jar"
MIN_JAVA=21
JAR="$(cd "$(dirname "$0")" && pwd)/fsm-trace-client-$VERSION.jar"

fail() {
  echo "$1" >&2
  exit 1
}

# Prints the major version of a java command, nothing if it can't be executed.
java_version() {
  "$1" -version 2>&1 | sed -n 's/.*version "\([0-9]*\).*/\1/p' | head -n 1 || true
}

# JAVA_HOME is used first, then the path.
JAVA=
FOUND=
for candidate in "${JAVA_HOME:+$JAVA_HOME/bin/java}" java; do
  [ -n "$candidate" ] || continue
  version=$(java_version "$candidate")
  [ -n "$version" ] || continue
  if [ "$version" -ge "$MIN_JAVA" ]; then
    JAVA=$candidate
    break
  fi
  # Java 8 calls itself "1.8".
  FOUND="$FOUND, found only version $version ($candidate)"
done
[ -n "$JAVA" ] || fail "The trace client needs Java $MIN_JAVA or newer$FOUND. Install it or set JAVA_HOME."

if [ ! -f "$JAR" ]; then
  echo "Downloading $URL"
  PART="$JAR.$$.part"
  trap 'rm -f "$PART"' EXIT
  if command -v curl >/dev/null 2>&1; then
    curl -fL --progress-bar -o "$PART" "$URL" || fail "The download failed."
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$PART" "$URL" || fail "The download failed."
  else
    fail "The download needs curl or wget."
  fi

  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum < "$PART")
  else
    actual=$(shasum -a 256 < "$PART")
  fi
  [ "${actual%% *}" = "$SHA256" ] || fail "The downloaded file has a wrong checksum, it was deleted."
  mv "$PART" "$JAR"
  trap - EXIT
fi

exec "$JAVA" -jar "$JAR" "$@"
