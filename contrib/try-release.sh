#!/usr/bin/env bash
set -euo pipefail

readonly image="docker.io/library/debian:11-slim"

[[ $# -eq 1 && -f "$1" ]] || {
  echo "usage: contrib/try-release.sh <archive.tar.gz>" >&2
  echo "starts the kernel of a release in a container with an old system" >&2
  exit 2
}
archive="$(realpath "$1")"

podman run --rm --network none --volume "$archive:/release.tar.gz:ro,Z" "$image" bash -euo pipefail -c '
  useradd --create-home someone
  tar -xzf /release.tar.gz -C /home/someone --strip-components 1
  mkdir -m 0700 /run/someone
  chown -R someone /home/someone /run/someone
  su someone -s /bin/bash -c "
    set -euo pipefail
    export XDG_RUNTIME_DIR=/run/someone PATH=\$HOME/bin:\$PATH
    cd ~
    grusmi --version
    printf \"Program hello\n\nReturn \\\"hello\\\"\n\" >hello.grus
    grusmi daemon start
    digest=\$({ grusmi run hello.grus 2>&1 || true; } | grep --only-matching --extended-regexp \"[0-9a-f]{64}\" | head -1)
    test \"\$(grusmi run hello.grus --digest \$digest)\" = hello
    grusmi ps
    for driver in drivers/*/; do
      \${driver}\$(basename \$driver) --manifest | cmp - \${driver}driver.toml
    done
    grusmi daemon stop
  "
'
echo "try-release: $(basename "$archive") starts on $image"
