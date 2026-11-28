#!/usr/bin/env bash
# Smoke-test real S3 clients against a fresh local node: AWS CLI, rclone and
# the MinIO client (each from its container image, so nothing is installed).
#
#   scripts/smoke-clients.sh
#
# Each client creates a bucket, uploads small files and a 24 MiB file
# (multipart), lists, downloads and compares checksums, then cleans up.
set -euo pipefail
source "$HOME/.cargo/env" 2>/dev/null || true
cd "$(dirname "$0")/.."

port=${PORT:-9200}
endpoint=http://127.0.0.1:$port
key=JSSMOKEKEY0000000001
secret=smoke-secret-key-0123456789abcdefghij
AWS_IMAGE=${AWS_IMAGE:-amazon/aws-cli:2.27.49}
RCLONE_IMAGE=${RCLONE_IMAGE:-rclone/rclone:1.70.3}
# The MinIO client is archived: no images or binaries are published any more
# (dl.min.io answers 410, Docker Hub refuses the pull). Build the last release
# we tested (RELEASE.2025-04-16T18-13-26Z) from the Go module proxy, or point
# MC_BIN at an existing binary.
MC_COMMIT=${MC_COMMIT:-b00526b153a31b36767991a4f5ce2cced435ee8e}
GO_IMAGE=${GO_IMAGE:-golang:1.24}

cargo build --release -q -p storage-server
work=$(mktemp -d)
data=$work/data
cleanup() {
  [ -n "${server:-}" ] && kill "$server" 2>/dev/null && wait "$server" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

JAFARI_SERVER__LISTEN=127.0.0.1:$port \
JAFARI_ADMIN__LISTEN=127.0.0.1:$((port + 1)) \
JAFARI_STORAGE__DATA_DIR="$data" \
JAFARI_STORAGE__MIN_FREE_BYTES=0 \
JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=$key \
JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=$secret \
JAFARI_LOGGING__LEVEL=warn \
  ./target/release/jafari-storage serve &
server=$!
for _ in $(seq 50); do
  curl -sf "http://127.0.0.1:$((port + 1))/health/ready" >/dev/null && break
  sleep 0.2
done

src=$work/src
mkdir -p "$src/dir/nested" "$work/out"
echo "hello from jafari" > "$src/hello.txt"
printf 'unicode ключ ✓\n' > "$src/dir/ünïcødé файл.txt"
head -c 300000 /dev/urandom > "$src/dir/nested/blob.bin"
head -c $((24 * 1024 * 1024)) /dev/urandom > "$src/big.bin"
chmod -R a+rwX "$work"
(cd "$src" && find . -type f -exec sha256sum {} + | sort -k2) > "$work/expected.sha256"

failures=0
step() { # name, command...
  local name=$1
  shift
  if "$@" >"$work/step.log" 2>&1; then
    echo "  ok    $name"
  else
    echo "  FAIL  $name"
    sed 's/^/        /' "$work/step.log" | tail -15
    failures=$((failures + 1))
  fi
}
same_tree() { # dir
  (cd "$1" && find . -type f -exec sha256sum {} + | sort -k2) | diff - "$work/expected.sha256"
}
fresh_out() { rm -rf "$work/out" && mkdir -p "$work/out" && chmod a+rwX "$work/out"; }

docker_run() { docker run --rm --network host -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$work:/work" "$@"; }

aws() {
  docker_run -e AWS_ACCESS_KEY_ID=$key -e AWS_SECRET_ACCESS_KEY=$secret \
    -e AWS_DEFAULT_REGION=us-east-1 "$AWS_IMAGE" --endpoint-url "$endpoint" "$@"
}
echo "AWS CLI ($AWS_IMAGE)"
step "s3 mb" aws s3 mb s3://aws-smoke
step "s3 cp (24 MiB, multipart)" aws s3 cp /work/src/big.bin s3://aws-smoke/big.bin
step "s3 sync up" aws s3 sync /work/src s3://aws-smoke/tree
# Not grep -q: it would close the pipe early and fail aws with EPIPE.
aws_ls() { aws s3 ls --recursive s3://aws-smoke/tree | grep 'nested/blob.bin' >/dev/null; }
step "s3 ls --recursive" aws_ls
fresh_out
aws_down() { aws s3 sync s3://aws-smoke/tree /work/out && same_tree "$work/out"; }
step "s3 sync down + checksums" aws_down
step "s3api head-object" aws s3api head-object --bucket aws-smoke --key big.bin
aws_tags() {
  aws s3api put-object-tagging --bucket aws-smoke --key big.bin --tagging 'TagSet=[{Key=k,Value=v}]' &&
    aws s3api get-object-tagging --bucket aws-smoke --key big.bin | grep -q '"Value": "v"'
}
step "s3api put/get-object-tagging" aws_tags
aws_presign() {
  local url
  url=$(aws s3 presign s3://aws-smoke/tree/hello.txt) && curl -sf "$url" | grep -q 'hello from jafari'
}
step "presign + curl" aws_presign
aws_cleanup() { aws s3 rm --recursive s3://aws-smoke && aws s3 rb s3://aws-smoke; }
step "s3 rm --recursive + rb" aws_cleanup

rclone() {
  docker_run -e RCLONE_CONFIG_JS_TYPE=s3 -e RCLONE_CONFIG_JS_PROVIDER=Other \
    -e RCLONE_CONFIG_JS_ACCESS_KEY_ID=$key -e RCLONE_CONFIG_JS_SECRET_ACCESS_KEY=$secret \
    -e RCLONE_CONFIG_JS_ENDPOINT=$endpoint -e RCLONE_CONFIG_JS_REGION=us-east-1 \
    -e RCLONE_CONFIG_JS_FORCE_PATH_STYLE=true "$RCLONE_IMAGE" "$@"
}
echo "rclone ($RCLONE_IMAGE)"
step "mkdir" rclone mkdir js:rclone-smoke
step "copy (multipart for big.bin)" rclone copy --s3-upload-cutoff 8M --s3-chunk-size 5M /work/src js:rclone-smoke
step "check (size + MD5)" rclone check /work/src js:rclone-smoke
fresh_out
rclone_down() { rclone copy js:rclone-smoke /work/out && same_tree "$work/out"; }
step "copy down + checksums" rclone_down
step "lsjson --recursive" rclone lsjson --recursive js:rclone-smoke
step "purge" rclone purge js:rclone-smoke

if [ -z "${MC_BIN:-}" ]; then
  mkdir -p "$work/bin"
  docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -e GOPATH=/tmp/go \
    -e GOCACHE=/tmp/gocache -e CGO_ENABLED=0 -e GOBIN=/out -v "$work/bin:/out" \
    "$GO_IMAGE" go install "github.com/minio/mc@$MC_COMMIT"
  MC_BIN=$work/bin/mc
fi
mc() {
  docker_run -v "$MC_BIN:/usr/local/bin/mc:ro" --entrypoint sh "$GO_IMAGE" -c \
    "mc alias set js $endpoint $key $secret --api S3v4 --path on >/dev/null && mc $*"
}
echo "MinIO client (mc @ ${MC_COMMIT:0:12})"
step "mb" mc mb js/mc-smoke
step "mirror up (multipart for big.bin)" mc mirror /work/src js/mc-smoke
step "ls --recursive" mc ls --recursive js/mc-smoke
step "stat" mc stat js/mc-smoke/big.bin
mc_diff() {
  local diff
  diff=$(mc diff /work/src js/mc-smoke) && [ -z "$diff" ]
}
step "diff (no differences)" mc_diff
fresh_out
mc_down() { mc mirror js/mc-smoke /work/out && same_tree "$work/out"; }
step "mirror down + checksums" mc_down
mc_cleanup() { mc rm --recursive --force js/mc-smoke && mc rb js/mc-smoke; }
step "rm --recursive --force + rb" mc_cleanup

if [ "$failures" -eq 0 ]; then
  echo "ALL CLIENT SMOKE TESTS PASSED"
else
  echo "$failures STEP(S) FAILED"
  exit 1
fi
