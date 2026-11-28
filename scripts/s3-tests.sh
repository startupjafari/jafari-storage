#!/usr/bin/env bash
# Run the Ceph s3-tests suite against a fresh local node.
#
#   scripts/s3-tests.sh [pytest args...]
#
# Default selection: s3tests/functional/test_s3.py and test_headers.py,
# without features Jafari Storage does not implement (see EXCLUDE below).
# Environment: S3TESTS_REF (pinned commit), S3TESTS_DIR (existing checkout),
# PYTHON_IMAGE (python:3.12-slim; used through Docker), PORT (8000).
# Results: target/s3-tests/report.xml (JUnit) and summary.txt.
set -euo pipefail
source "$HOME/.cargo/env" 2>/dev/null || true
cd "$(dirname "$0")/.."

# A full commit id: GitHub serves `fetch <sha>` only for complete ids.
ref=${S3TESTS_REF:-5b3987116eca0b4b8fa57d6b10f3db57bab196b6}
port=${PORT:-8000}
out=$PWD/target/s3-tests
mkdir -p "$out"
if [ -n "${S3TESTS_DIR:-}" ]; then
  dir=$S3TESTS_DIR # an existing checkout, used as it is
else
  # Fresh every run: target/ may be restored from a CI cache with a stale or
  # partial clone ("unable to read tree"). One commit, no history.
  dir=$out/s3-tests
  rm -rf "$dir"
  git init -q "$dir"
  git -C "$dir" fetch -q --depth 1 https://github.com/ceph/s3-tests.git "$ref"
  git -C "$dir" checkout -q --detach FETCH_HEAD
fi

cargo build --release -q -p storage-server
data=$(mktemp -d)
cleanup() {
  [ -n "${server:-}" ] && kill "$server" 2>/dev/null && wait "$server" 2>/dev/null || true
  rm -rf "$data"
}
trap cleanup EXIT

export JAFARI_SERVER__LISTEN=127.0.0.1:$port
export JAFARI_ADMIN__LISTEN=127.0.0.1:$((port + 1))
export JAFARI_STORAGE__DATA_DIR=$data
export JAFARI_STORAGE__MIN_FREE_BYTES=0
export JAFARI_LOGGING__LEVEL=warn
bin=./target/release/jafari-storage

key() { # role -> "id secret"
  $bin keys create --role "$1" | awk '/Access key id/ {id=$4} /Secret access key/ {s=$4} END {print id, s}'
}
read -r main_id main_secret < <(key owner)
read -r alt_id alt_secret < <(key owner)
read -r tenant_id tenant_secret < <(key owner)

$bin serve &
server=$!
for _ in $(seq 50); do
  curl -sf "http://127.0.0.1:$((port + 1))/health/ready" >/dev/null && break
  sleep 0.2
done

cat > "$out/s3tests.conf" <<CONF
[DEFAULT]
host = 127.0.0.1
port = $port
is_secure = False
ssl_verify = False

[fixtures]
bucket prefix = jafari-{random}-

[s3 main]
display_name = main
user_id = usr_root
email = main@example.com
# us-east-1 answers GetBucketLocation with an empty LocationConstraint.
api_name =
access_key = $main_id
secret_key = $main_secret

[s3 alt]
display_name = alt
user_id = usr_root
email = alt@example.com
access_key = $alt_id
secret_key = $alt_secret

[s3 tenant]
display_name = tenant
user_id = usr_root
email = tenant@example.com
access_key = $tenant_id
secret_key = $tenant_secret
tenant = ten_default

[iam]
email = iam@example.com
user_id = usr_root
access_key = $main_id
secret_key = $main_secret
display_name = iam

[iam root]
access_key = $main_id
secret_key = $main_secret
user_id = usr_root
email = root@example.com

[iam alt root]
access_key = $alt_id
secret_key = $alt_secret
user_id = usr_root
email = altroot@example.com
CONF

# Features outside the implemented S3 subset (see docs/api/s3-compatibility.md),
# and tests of RGW-specific behaviour.
EXCLUDE="not (fails_on_aws or fails_on_rgw or appendobject or auth_aws2 or bucket_logging \
or bucket_logging_cleanup or bucket_encryption or encryption or sse_s3 or object_lock \
or s3website or s3website_routing_rules or s3website_redirect_location or s3select \
or cloud_transition or cloud_restore or lifecycle_transition or lifecycle_expiration \
or storage_class or iam_account or iam_cross_account or iam_role or iam_tenant or iam_user \
or user_policy or role_policy or group or group_policy or session_policy or sns or s3control \
or test_of_sts or webidentity_test or object_ownership or abac_test or fails_with_subdomain \
or token_claims_trust_policy_test or token_principal_tag_role_policy_test \
or token_request_tag_trust_policy_test or token_resource_tags_test or token_role_tags_test \
or token_tag_keys_test)"

args=("$@")
[ ${#args[@]} -eq 0 ] && args=(s3tests/functional/test_s3.py s3tests/functional/test_headers.py -m "$EXCLUDE")

docker run --rm --network host -u "$(id -u):$(id -g)" -e HOME=/tmp \
  -v "$dir:/s3-tests" -v "$out:/out" -w /s3-tests \
  -e S3TEST_CONF=/out/s3tests.conf \
  "${PYTHON_IMAGE:-python:3.12-slim}" sh -c '
    pip install -q --user --no-warn-script-location -r requirements.txt >/dev/null 2>&1 &&
    python -m pytest -q -p no:cacheprovider -o junit_family=xunit2 \
      --junitxml=/out/report.xml "$@" | tail -n 400' -- "${args[@]}" | tee "$out/summary.txt" || true

# Regression guard: fail when fewer tests pass than MIN_PASSED (known gaps,
# such as ACLs or SigV2, fail by design and are listed in
# docs/api/s3-compatibility.md).
passed=$(grep -oE '[0-9]+ passed' "$out/summary.txt" | tail -1 | grep -oE '[0-9]+' || echo 0)
echo "s3-tests: $passed passed (minimum ${MIN_PASSED:-0})"
[ "$passed" -ge "${MIN_PASSED:-0}" ]
