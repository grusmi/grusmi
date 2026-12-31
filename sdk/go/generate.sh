#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="${here}/../.."
proto_root="${repo}/crates/grusmi-proto/proto"
tools="${repo}/target/go-generators"

readonly protoc_version="libprotoc 36.2"
readonly gen_go="google.golang.org/protobuf/cmd/protoc-gen-go@v1.36.11"
readonly gen_go_grpc="google.golang.org/grpc/cmd/protoc-gen-go-grpc@v1.6.0"

locked_protoc() {
  local host
  host="$(rustc -vV | sed -n 's/^host: //p')"
  cargo metadata --quiet --locked --format-version 1 --filter-platform "${host}" \
    --manifest-path "${repo}/Cargo.toml" |
    python3 -c '
import json, os, platform, sys
name = "protoc-bin-vendored-linux-" + platform.machine().replace("aarch64", "aarch_64")
packages = json.load(sys.stdin)["packages"]
manifest = next(package["manifest_path"] for package in packages if package["name"] == name)
print(os.path.join(os.path.dirname(manifest), "bin", "protoc"))
'
}

protoc="${PROTOC:-$(locked_protoc)}"
found="$("${protoc}" --version)"
if [[ "${found}" != "${protoc_version}" ]]; then
  echo "generate: ${protoc} is ${found}, not ${protoc_version}" >&2
  exit 1
fi

mkdir -p "${tools}"
GOBIN="$(cd "${tools}" && pwd)"
export GOBIN
go install "${gen_go}"
go install "${gen_go_grpc}"

"${protoc}" \
  -I "${proto_root}" \
  --plugin="${GOBIN}/protoc-gen-go" \
  --plugin="${GOBIN}/protoc-gen-go-grpc" \
  --go_out="${here}/grusmiv1" --go_opt=paths=source_relative \
  --go-grpc_out="${here}/grusmiv1" --go-grpc_opt=paths=source_relative \
  "${proto_root}/grusmi/v1/kernel.proto"

mv "${here}/grusmiv1/grusmi/v1/"*.go "${here}/grusmiv1/"
rm -r "${here}/grusmiv1/grusmi"
