#!/bin/sh
# Mirrors the linuxserver.io init: remap user "abc" to PUID/PGID, apply UMASK,
# make sure abc owns the config dir, then drop root and run the app.
set -e

if [ "$(id -u)" = "0" ]; then
    PUID=${PUID:-911}
    PGID=${PGID:-911}

    groupmod -o -g "$PGID" abc
    usermod -o -u "$PUID" abc

    mkdir -p "$CONFIG_DIR"
    chown -R abc:abc "$CONFIG_DIR"

    if [ -n "$UMASK" ]; then
        umask "$UMASK"
    fi

    echo "───────────────────────────────"
    echo "Kids Meds"
    echo "User UID:    $(id -u abc)"
    echo "User GID:    $(id -g abc)"
    echo "Timezone:    ${TZ:-Etc/UTC}"
    echo "Config dir:  $CONFIG_DIR"
    echo "───────────────────────────────"

    exec setpriv --reuid=abc --regid=abc --init-groups "$@"
fi

# Already running as a non-root user (e.g. docker run --user): just start.
exec "$@"
