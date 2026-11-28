#!/usr/bin/env bash
# Seed the local demo stand (scripts/dev-stand.sh start) with data of every
# kind, through the public APIs only: S3 (aws-cli in Docker, curl SigV4), JTP
# (curl SigV4, the JavaScript SDK for delta and resumable uploads) and the
# admin API (curl with the admin token).
#
# Idempotent: settings are re-applied, object uploads and other one-off steps
# are recorded in .dev-stand/seed-state/ and skipped on the next run
# (SEED_FORCE=1 runs them again).
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/dev-seed.sh [--force]

Seeds the running demo stand (primary 127.0.0.1:9000/9001, archive
127.0.0.1:9300/9301) with buckets, objects, versions, storage classes, media,
keys, users, roles, intents, relations, migrations and maintenance runs, then
prints every URL and credential.

Environment:
  JAFARI_STAND_ROOT  checkout whose .dev-stand/ holds the stand (default: this repo)
  SEED_FORCE=1       repeat one-off steps (uploads, migrations, KEK rotation)
  --force            same as SEED_FORCE=1

Needs: docker (amazon/aws-cli:2.27.49), curl, jq, python3, ffmpeg, node 18+.
EOF
}

case "${1:-}" in
  -h | --help | help)
    usage
    exit 0
    ;;
  --force) SEED_FORCE=1 ;;
  "") ;;
  *)
    usage >&2
    exit 2
    ;;
esac

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SOURCE_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)
STAND_ROOT=$(cd "${JAFARI_STAND_ROOT:-$SOURCE_ROOT}" && pwd)
STAND_DIR="$STAND_ROOT/.dev-stand"
WORK="$STAND_DIR/seed-work"
STATE="$STAND_DIR/seed-state"
KEYS_FILE="$STAND_DIR/seed-keys.json"
CREDS_FILE="$STAND_DIR/seed-credentials.txt"
SEED_FORCE=${SEED_FORCE:-0}

S3="http://127.0.0.1:9000"
ADMIN="http://127.0.0.1:9001"
ARCHIVE_S3="http://127.0.0.1:9300"
ARCHIVE_ADMIN="http://127.0.0.1:9301"
OIDC_ISSUER="http://127.0.0.1:8090/jafari"
REGION="us-east-1"
AWS_IMAGE="amazon/aws-cli:2.27.49"

# Must match scripts/dev-stand.sh.
ADMIN_TOKEN="dev-admin-token-change-me"
ROOT_KEY="JSDEVROOT00000000001"
ROOT_SECRET="devstand-primary-root-secret-2026-000001"
ARCHIVE_ROOT_KEY="JSDEVARCHIVE00000001"
ARCHIVE_ROOT_SECRET="devstand-archive-root-secret-2026-000001"
DEMO_PASSWORD="jafari-demo-2026"

BUCKETS=(documents invoices media public-assets backups logs archive-2024)

log() { printf '\033[1;32m[seed]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[seed]\033[0m %s\n' "$*" >&2; }
die() {
  printf '\033[1;31m[seed]\033[0m %s\n' "$*" >&2
  exit 1
}

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# ---- helpers -----------------------------------------------------------------------

# step NAME FUNCTION: run a one-off step once (see SEED_FORCE).
step() {
  local name=$1 fn=$2
  if [[ -f "$STATE/$name" && "$SEED_FORCE" != 1 ]]; then
    log "skip $name (done before)"
    return
  fi
  log "== $name"
  "$fn"
  touch "$STATE/$name"
}

# api METHOD PATH [JSON]: admin API call; sets API_STATUS and API_BODY.
api() {
  local method=$1 path=$2 body=${3-} args
  args=(-sS -X "$method" -H "Authorization: Bearer $ADMIN_TOKEN" -o "$TMP/api" -w '%{http_code}')
  [[ -n "$body" ]] && args+=(-H 'content-type: application/json' --data-binary "$body")
  API_STATUS=$(curl "${args[@]}" "${API_BASE:-$ADMIN}$path")
  API_BODY=$(<"$TMP/api")
}

# api_ok METHOD PATH [JSON] [ACCEPTED_STATUS...]: like api, dies unless 2xx or accepted.
api_ok() {
  local method=$1 path=$2 body=${3-}
  shift 3 2>/dev/null || shift $#
  api "$method" "$path" "$body"
  [[ "$API_STATUS" == 2* ]] && return 0
  local accepted
  for accepted in "$@"; do
    [[ "$API_STATUS" == "$accepted" ]] && return 0
  done
  die "$method $path -> $API_STATUS $API_BODY"
}

# sig KEY SECRET: curl options for SigV4 with an access key.
sig() { printf '%s\n' --aws-sigv4 "aws:amz:$REGION:s3" --user "$1:$2"; }

# s3 KEY SECRET METHOD PATH [curl args...]: a signed S3/JTP request; prints
# the HTTP status, the body goes to $TMP/s3.
s3() {
  local key=$1 secret=$2 method=$3 path=$4
  shift 4
  local sigs
  mapfile -t sigs < <(sig "$key" "$secret")
  curl -sS -X "$method" "${sigs[@]}" -o "$TMP/s3" -w '%{http_code}' "$@" "${S3_BASE:-$S3}$path"
}

# put FILE BUCKET KEY [curl args...]: upload a file with the root key.
put() {
  local file=$1 bucket=$2 key=$3 status
  shift 3
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" PUT "/$bucket/$key" -T "$file" \
    -H "content-type: $(content_type "$file")" "$@")
  [[ "$status" == 200 ]] || die "PUT $bucket/$key -> $status $(<"$TMP/s3")"
}

# jtp METHOD PATH [JSON]: a JTP call with the root key; prints the body.
jtp() {
  local method=$1 path=$2 body=${3-} status args=()
  [[ -n "$body" ]] && args=(-H 'content-type: application/json' --data-binary "$body")
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" "$method" "$path" "${args[@]}")
  [[ "$status" == 2* ]] || die "JTP $method $path -> $status $(<"$TMP/s3")"
  cat "$TMP/s3"
}

content_type() {
  case "$1" in
    *.md) echo "text/markdown; charset=utf-8" ;;
    *.txt | *.log) echo "text/plain; charset=utf-8" ;;
    *.csv) echo "text/csv; charset=utf-8" ;;
    *.json) echo "application/json" ;;
    *.html) echo "text/html; charset=utf-8" ;;
    *.css) echo "text/css" ;;
    *.js) echo "text/javascript" ;;
    *.svg) echo "image/svg+xml" ;;
    *.png) echo "image/png" ;;
    *.jpg | *.jpeg) echo "image/jpeg" ;;
    *.webp) echo "image/webp" ;;
    *.mp4) echo "video/mp4" ;;
    *.mov) echo "video/quicktime" ;;
    *.gz) echo "application/gzip" ;;
    *.tar) echo "application/x-tar" ;;
    *.sql) echo "application/sql" ;;
    *.pdf) echo "application/pdf" ;;
    *.woff2) echo "font/woff2" ;;
    *) echo "application/octet-stream" ;;
  esac
}

# aws_as KEY SECRET ARGS...: aws-cli in Docker (host network, /work = $WORK).
aws_as() {
  local key=$1 secret=$2
  shift 2
  docker run --rm --network host --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -e AWS_ACCESS_KEY_ID="$key" -e AWS_SECRET_ACCESS_KEY="$secret" \
    -e AWS_DEFAULT_REGION="$REGION" -e AWS_PAGER= -e AWS_ENDPOINT_URL="${AWS_ENDPOINT:-$S3}" \
    -v "$WORK:/work" -w /work "$AWS_IMAGE" "$@"
}
aws_root() { aws_as "$ROOT_KEY" "$ROOT_SECRET" "$@"; }

# aws_script FILE: run a bash script of aws commands in one container (root key).
aws_script() {
  docker run --rm --network host --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -e AWS_ACCESS_KEY_ID="$ROOT_KEY" -e AWS_SECRET_ACCESS_KEY="$ROOT_SECRET" \
    -e AWS_DEFAULT_REGION="$REGION" -e AWS_PAGER= -e AWS_ENDPOINT_URL="$S3" \
    -v "$WORK:/work" -w /work --entrypoint bash "$AWS_IMAGE" -euo pipefail "/work/${1#"$WORK/"}"
}

key_field() { jq -r --arg n "$1" --arg f "$2" '.[$n][$f] // empty' "$KEYS_FILE"; }

wait_for() { # SECONDS DESCRIPTION FUNCTION
  local timeout=$1 what=$2 fn=$3 waited=0
  until "$fn"; do
    ((waited >= timeout)) && {
      warn "$what: still not done after ${timeout}s, moving on"
      return 0
    }
    sleep 3
    waited=$((waited + 3))
  done
}

# ---- preflight ---------------------------------------------------------------------

preflight() {
  local tool
  for tool in docker curl jq python3 ffmpeg node; do
    command -v "$tool" >/dev/null || die "$tool is required"
  done
  curl -fsS -o /dev/null "$ADMIN/health/ready" || die "the primary is not ready at $ADMIN; run scripts/dev-stand.sh start"
  curl -fsS -o /dev/null "$ARCHIVE_ADMIN/health/ready" || die "the archive node is not ready at $ARCHIVE_ADMIN"
  docker image inspect "$AWS_IMAGE" >/dev/null 2>&1 || docker pull -q "$AWS_IMAGE" >/dev/null
  mkdir -p "$WORK" "$STATE"
  [[ -f "$KEYS_FILE" ]] || echo '{}' >"$KEYS_FILE"
  OIDC=0
  curl -fsS -o /dev/null "$OIDC_ISSUER/.well-known/openid-configuration" 2>/dev/null && OIDC=1
  if [[ ! -d "$SOURCE_ROOT/sdks/js/node_modules/@noble/hashes" ]]; then
    log "installing the JavaScript SDK's dependency (sdks/js)"
    npm ci --prefix "$SOURCE_ROOT/sdks/js" --no-audit --no-fund --loglevel=error >/dev/null
  fi
}

# ---- content -----------------------------------------------------------------------

generate_documents() {
  rm -rf "$WORK/content"
  mkdir -p "$WORK/content"
  python3 - "$WORK/content" <<'PY'
import csv, io, json, os, random, sys
from datetime import date, timedelta

root = sys.argv[1]
rnd = random.Random(2026)

def write(path, text):
    full = os.path.join(root, path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    with open(full, "w", encoding="utf-8") as f:
        f.write(text)

customers = [
    ("ACME Corporation", "US", "US-94-1234567", "USD"),
    ("Globex GmbH", "DE", "DE811234567", "EUR"),
    ("Initech Ltd", "GB", "GB123456789", "GBP"),
    ("Umbrella Health", "NL", "NL123456789B01", "EUR"),
    ("ООО «Ромашка»", "RU", "7701234567", "RUB"),
    ("АО «Северный ветер»", "RU", "7809876543", "RUB"),
    ("Stark Logistics", "US", "US-27-7654321", "USD"),
    ("Wayne Media", "US", "US-11-2223334", "USD"),
]
items_en = [
    ("Object storage, 10 TB tier, monthly", 1, 1450.00),
    ("Media processing minutes (renditions)", 1200, 0.04),
    ("Premium support, business hours", 1, 600.00),
    ("Data migration services, per day", 3, 950.00),
    ("Egress traffic, per TB", 4, 45.00),
    ("Smart Cache add-on", 1, 220.00),
    ("Archive tier (GLACIER), per TB", 20, 4.00),
]
items_ru = [
    ("Хранение объектов, тариф 10 ТБ, месяц", 1, 120000.00),
    ("Обработка медиа (рендеринг превью), минуты", 1500, 3.50),
    ("Техническая поддержка, рабочие часы", 1, 45000.00),
    ("Миграция данных, человеко-день", 2, 60000.00),
    ("Исходящий трафик, за ТБ", 5, 3500.00),
]

# ---- invoices: JSON plus a monthly CSV ledger
inv_no = 1000
for year, months in ((2024, range(1, 13)), (2025, range(1, 12))):
    for month in months:
        ledger = io.StringIO()
        w = csv.writer(ledger)
        w.writerow(["invoice", "date", "customer", "currency", "total", "status"])
        for _ in range(4 if year == 2024 else 4):
            inv_no += 1
            name, country, vat, currency = rnd.choice(customers)
            ru = country == "RU"
            issued = date(year, month, rnd.randint(1, 26))
            lines = []
            for desc, qty, price in rnd.sample(items_ru if ru else items_en, rnd.randint(1, 3)):
                q = qty if qty > 1 else rnd.randint(1, 3)
                lines.append({"description": desc, "quantity": q, "unitPrice": price, "amount": round(q * price, 2)})
            total = round(sum(l["amount"] for l in lines), 2)
            status = rnd.choices(["paid", "unpaid", "overdue"], [6, 2, 1])[0]
            doc = {
                "invoiceNumber": f"INV-{year}-{inv_no}",
                "issueDate": issued.isoformat(),
                "dueDate": (issued + timedelta(days=30)).isoformat(),
                "seller": {"name": "Jafari Cloud Services", "vatId": "EU372000041"},
                "customer": {"name": name, "country": country, "vatId": vat},
                "currency": currency,
                "lines": lines,
                "total": total,
                "status": status,
                "notes": ("Оплата по счёту в течение 30 дней. НДС не облагается." if ru
                          else "Payment due within 30 days. Thank you for your business."),
            }
            write(f"invoices/{year}/{month:02d}/INV-{year}-{inv_no}.json", json.dumps(doc, ensure_ascii=False, indent=2))
            w.writerow([doc["invoiceNumber"], doc["issueDate"], name, currency, total, status])
        write(f"invoices/{year}/{month:02d}/ledger-{year}-{month:02d}.csv", ledger.getvalue())

# ---- contracts
contracts = {
    "contracts/2024/acme-master-services-agreement.md": """# Master Services Agreement — ACME Corporation

**Effective date:** 2024-02-01  **Term:** 36 months  **Governing law:** State of Delaware

## 1. Services
Jafari Cloud Services provides S3-compatible object storage, media processing and
archive tiering to ACME Corporation as described in Order Form #A-2024-17.

## 2. Service levels
Monthly availability of 99.95 %. Service credits of 10 % for each 0.1 % below target,
capped at 50 % of the monthly fee.

## 3. Data protection
Customer data is encrypted at rest with AES-256-GCM. Data residency: United States.
Sub-processors are listed in Annex B. Breach notification within 48 hours.

## 4. Fees and payment
Invoices are issued monthly in USD and are payable within 30 days (net 30).

## 5. Termination
Either party may terminate for material breach not cured within 30 days of notice.
Upon termination, the customer may export all data for 60 days.
""",
    "contracts/2024/globex-nda.md": """# Mutual Non-Disclosure Agreement — Globex GmbH

Date: 2024-04-12

The parties intend to evaluate a partnership on edge caching and media delivery.
Confidential information includes architecture documents, pricing, roadmaps and
customer lists. Obligations survive for five (5) years after disclosure.
Return or destroy confidential information on request within 15 business days.
""",
    "contracts/2024/office-lease-berlin.md": """# Office Lease — Berlin, Torstraße 140

Landlord: Torhaus Immobilien GmbH. Tenant: Jafari Cloud Services.
Premises: 420 m², 3rd floor. Monthly rent: EUR 11,340 plus service charges.
Lease term: 2024-07-01 to 2029-06-30, with one renewal option of five years.
Deposit: three months' rent. Indexation annually by the German CPI.
""",
    "contracts/2025/dogovor-postavki-romashka.md": """# Договор поставки услуг хранения № 25/ХР-014

г. Москва, 15 января 2025 г.

ООО «Ромашка» (Заказчик) и Jafari Cloud Services (Исполнитель) заключили настоящий договор.

## 1. Предмет договора
Исполнитель предоставляет услуги объектного хранения, совместимого с S3, а также
архивного хранения и обработки медиафайлов.

## 2. Стоимость и порядок расчётов
Стоимость услуг определяется тарифом «Бизнес 10 ТБ» и составляет 120 000 рублей в месяц.
Оплата производится ежемесячно в течение 30 дней после выставления счёта.

## 3. Конфиденциальность и персональные данные
Данные Заказчика хранятся на территории Российской Федерации и шифруются (AES-256).

## 4. Срок действия
Договор действует до 31 декабря 2026 года с автоматической пролонгацией.
""",
    "contracts/2025/dogovor-arendy-sklada.md": """# Договор аренды складского помещения

Арендодатель: АО «Северный ветер». Арендатор: Jafari Cloud Services.
Площадь: 1 200 м², г. Санкт-Петербург, Промышленная ул., 7.
Арендная плата: 540 000 рублей в месяц, включая коммунальные платежи.
Срок аренды: 11 месяцев с правом пролонгации. Залог: одна месячная плата.
""",
    "contracts/2025/stark-logistics-dpa.md": """# Data Processing Addendum — Stark Logistics

This DPA supplements the Master Services Agreement dated 2025-03-03.
Processing purpose: storage and delivery of shipment photos and proof-of-delivery scans.
Retention: 24 months, then deletion through lifecycle expiration rules.
Security measures: encryption at rest, role-based access control, audit logging,
integrity scrubbing with BLAKE3 checksums, quarterly access reviews.
""",
}
for path, text in contracts.items():
    write(path, text)

# ---- meeting notes (weekly, English and Russian)
topics_en = [
    ("Storage migration to the archive tier", "Move 2023 backups to GLACIER; verify restores weekly."),
    ("Q3 budget review", "Cloud spend is 8 % under plan; egress costs grew 12 %."),
    ("Security audit follow-up", "Rotate the KEK, review access keys older than 90 days."),
    ("Mobile app release 4.2", "Avatar uploads switch to the avatar intent; BlurHash placeholders in the feed."),
    ("Hiring plan", "Two backend engineers and one SRE; interviews start next week."),
    ("Incident review: slow uploads", "Governor entered protection mode; raise upload slots after the disk upgrade."),
    ("Search relevance", "Hybrid search beats keyword search on invoices; tune snippet length."),
]
topics_ru = [
    ("Бюджет на четвёртый квартал", "Расходы на хранение ниже плана на 5 %, трафик вырос."),
    ("Миграция архива в холодное хранилище", "Перенести резервные копии 2023 года, проверить восстановление."),
    ("Отпуска и дежурства", "Согласовать график дежурств на новогодние праздники."),
    ("Аудит безопасности", "Отключить старые ключи доступа, включить аудит для всех бакетов."),
]
people = ["Mehman", "Olga", "Arthur", "Vera", "Maria", "Dmitry", "Sven", "Aiko"]
start = date(2025, 6, 2)
for week in range(26):
    day = start + timedelta(weeks=week)
    if week % 3 == 2:
        title, summary = topics_ru[week % len(topics_ru)]
        text = f"""# Протокол встречи: {title}

Дата: {day.isoformat()}
Участники: {", ".join(rnd.sample(people, 4))}

## Повестка
1. {title}
2. Статус задач с прошлой недели
3. Риски и блокеры

## Обсуждение
{summary} Команда согласилась с предложенным планом.

## Решения
- Ответственный за задачу: {rnd.choice(people)}
- Срок: {(day + timedelta(days=14)).isoformat()}

## Задачи
- [ ] Подготовить отчёт для руководства
- [ ] Обновить документацию
"""
    else:
        title, summary = topics_en[week % len(topics_en)]
        text = f"""# Meeting notes: {title}

Date: {day.isoformat()}
Attendees: {", ".join(rnd.sample(people, 4))}

## Agenda
1. {title}
2. Action items from last week
3. Risks and blockers

## Discussion
{summary}

## Decisions
- Owner: {rnd.choice(people)}
- Due: {(day + timedelta(days=14)).isoformat()}

## Action items
- [ ] Share the summary with stakeholders
- [ ] Update the runbook
"""
    write(f"meeting-notes/{day.year}/{day.isoformat()}-weekly-sync.md", text)

# ---- quarterly reports and their data
for q, (rev, cost) in enumerate([(1.82, 1.21), (2.05, 1.30), (2.31, 1.38), (2.64, 1.47)], start=1):
    write(f"reports/2025/q{q}-financial-report.md", f"""# Quarterly financial report — Q{q} 2025

## Highlights
- Revenue: USD {rev:.2f} M ({(rev / 1.6 - 1) * 100:.0f} % year over year)
- Operating costs: USD {cost:.2f} M
- Gross margin: {(1 - cost / rev) * 100:.1f} %
- Stored data: {120 + q * 35} TB, of which {30 + q * 12} TB in the archive tier

## Commentary
Growth came from media customers adopting intent-based processing (thumbnails,
renditions) and from the archive tier. Churn stayed below 1 % per month.

## Outlook
We expect continued growth from the EU region after the Berlin office opening.
""")
    rows = io.StringIO()
    w = csv.writer(rows)
    w.writerow(["month", "revenue_usd", "costs_usd", "stored_tb", "egress_tb", "customers"])
    for m in range(3):
        w.writerow([f"2025-{(q - 1) * 3 + m + 1:02d}", round(rev * 1e6 / 3 * rnd.uniform(0.9, 1.1)),
                    round(cost * 1e6 / 3 * rnd.uniform(0.9, 1.1)), 120 + q * 35 + m * 10,
                    round(rnd.uniform(40, 90), 1), 310 + q * 25 + m * 7])
    write(f"reports/data/kpi-2025-q{q}.csv", rows.getvalue())
write("reports/2025/annual-plan-ru.md", """# Годовой план на 2026 год

## Цели
1. Увеличить выручку на 35 % за счёт архивного хранения и обработки медиа.
2. Открыть второй регион хранения в Европе.
3. Сократить время восстановления из архива до 4 часов.

## Ключевые показатели
- Доступность сервиса: 99,95 %
- Время ответа на инциденты первого уровня: 15 минут
""")

# ---- policies, specs, datasets
write("hr/policies/remote-work-policy.md", """# Remote work policy

Employees may work remotely up to four days a week. Core hours are 11:00–15:00 CET.
Company laptops must use full-disk encryption. Customer data never leaves managed storage.
""")
write("hr/policies/vacation-policy.md", """# Vacation policy

Full-time employees receive 28 working days of paid vacation per year. Requests are
approved by the team lead at least two weeks in advance.
""")
write("hr/policies/politika-otpuskov-ru.md", """# Положение об отпусках

Сотрудникам предоставляется ежегодный оплачиваемый отпуск продолжительностью 28 календарных дней.
Заявление на отпуск подаётся не позднее чем за две недели.
""")
write("specs/smart-cache-design.md", """# Design: Smart Cache for remote tiers

L1 keeps small hot blobs in memory; L2 keeps copies of blobs stored on remote
backends (archive tier) on local disk. Admission prefers objects read twice.
Metrics: hits, misses, admissions and evictions per tier.
""")
write("specs/media-intents-v2.md", """# Spec: media intents v2

Uploads declare an intent (avatar, social-feed, product-photo). The intent policy
decides which renditions, posters and placeholders (BlurHash, ThumbHash) are made.
Delivery picks the best rendition for the client's width, DPR and formats.
""")
for i in range(8):
    records = [{"id": f"evt-{i}-{n}", "type": rnd.choice(["upload", "download", "delete", "restore"]),
                "bucket": rnd.choice(["media", "documents", "backups"]),
                "bytes": rnd.randint(1_000, 50_000_000), "latencyMs": rnd.randint(5, 900)}
               for n in range(40)]
    write(f"datasets/usage-events-{i:02d}.json", json.dumps({"events": records}, indent=1))

# ---- STANDARD_IA archive of 2023 notes
for m in range(1, 9):
    write(f"archive/2023/monthly-summary-2023-{m:02d}.md",
          f"# Monthly summary {m:02d}/2023\n\nTickets closed: {rnd.randint(80, 200)}. "
          f"Uptime: {rnd.uniform(99.9, 100):.3f} %. Notes kept for compliance (STANDARD_IA).\n")

# ---- versions of one contract and a draft that gets deleted
for v, change in enumerate(["initial draft", "pricing updated after negotiation",
                            "signed version, liability cap 12 months of fees"], start=1):
    write(f"versions/acme-order-form.v{v}.md",
          f"# Order form A-2024-17 (ACME Corporation)\n\nRevision {v}: {change}.\n\n"
          f"- Storage: 10 TB\n- Media processing: 50,000 minutes\n- Price: USD {1400 + v * 25}.00 per month\n")
write("versions/old-proposal.v1.md", "# Proposal (draft)\n\nFirst draft of the 2024 proposal.\n")
write("versions/old-proposal.v2.md", "# Proposal (draft)\n\nSecond draft, superseded by the MSA.\n")

# ---- logs
for d in range(1, 29):
    lines = []
    for n in range(rnd.randint(40, 120)):
        level = rnd.choices(["INFO", "WARN", "ERROR"], [20, 3, 1])[0]
        msg = rnd.choice(["request served", "cache miss for media/avatars", "slow upload detected",
                          "token refreshed", "job media:image completed", "lifecycle pass finished",
                          "retrying backend write", "user signed in"])
        lines.append(f"2025-11-{d:02d}T{n % 24:02d}:{n % 60:02d}:{(n * 7) % 60:02d}Z {level} api-{n % 3} {msg}")
    write(f"logs/app/2025/11/{d:02d}/api.log", "\n".join(lines) + "\n")
    if d % 2 == 0:
        write(f"logs/nginx/access-2025-11-{d:02d}.log", "\n".join(
            f'10.0.{n % 4}.{n % 250} - - [{d:02d}/Nov/2025:{n % 24:02d}:00:00 +0000] "GET /media/{n}.jpg HTTP/1.1" 200 {rnd.randint(2000, 90000)}'
            for n in range(80)) + "\n")
for n in range(5):
    write(f"logs/tmp/debug-dump-{n}.txt", f"temporary debug dump {n}\n" * 50)

# ---- public assets
write("public-assets/public/css/site.css", "body{font-family:Inter,sans-serif;margin:0}\n.hero{padding:4rem 2rem}\n" * 20)
write("public-assets/public/js/app.js", "export function init(){document.body.dataset.ready='1'}\n" * 30)
write("public-assets/public/index.html", "<!doctype html><title>Jafari demo</title><h1>Public assets</h1>\n")
write("public-assets/public/robots.txt", "User-agent: *\nAllow: /\n")
for name, color in [("logo", "#2563eb"), ("logo-dark", "#0f172a"), ("icon", "#16a34a"), ("badge", "#f59e0b")]:
    write(f"public-assets/brand/{name}.svg",
          f'<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128"><rect width="128" height="128" rx="24" fill="{color}"/>'
          f'<text x="64" y="80" font-size="56" text-anchor="middle" fill="#fff" font-family="sans-serif">J</text></svg>\n')
for i in range(6):
    write(f"public-assets/public/docs/guide-{i + 1}.html", f"<!doctype html><title>Guide {i + 1}</title><p>Getting started, part {i + 1}.</p>\n")

# ---- backups (SQL dumps, small) and archive-2024 content
for d in range(21, 28):
    write(f"backups/db/postgres-2025-11-{d}.sql",
          "".join(f"INSERT INTO events VALUES ({n}, 'event-{n}', now());\n" for n in range(2000 + d * 50)))
for name in ["ledger-2024-h1", "ledger-2024-h2", "audit-trail-2024", "customer-exports-2024", "web-analytics-2024"]:
    write(f"archive-2024/glacier/{name}.csv",
          "date,metric,value\n" + "".join(f"2024-{(n % 12) + 1:02d}-{(n % 28) + 1:02d},{name},{rnd.randint(1, 99999)}\n" for n in range(3000)))
# Larger than the L1 cache's item limit: read twice, it shows L2 misses and hits.
write("archive-2024/glacier/web-analytics-2024-full.csv",
      "date,page,visits,bounce_rate\n" + "".join(
          f"2024-{(n % 12) + 1:02d}-{(n % 28) + 1:02d},/page/{rnd.randint(1, 5000)},{rnd.randint(1, 99999)},{rnd.random():.4f}\n"
          for n in range(60000)))
write("archive-2024/glacier/README.md", "# Archive 2024\n\nCold data kept in GLACIER (instant retrieval, stored on the archive node).\n")
PY
  # Binary payloads: compressible dumps, an incompressible multipart object.
  mkdir -p "$WORK/content/archive-2024/deep-archive" "$WORK/big"
  local name
  for name in ledger-2023 mailboxes-2023 cctv-2023; do
    head -c $((3 * 1024 * 1024)) /dev/urandom | gzip -1 >"$WORK/content/archive-2024/deep-archive/$name.tar.gz"
  done
  [[ -f "$WORK/big/full-2025-11-27.tar" ]] || head -c $((64 * 1024 * 1024)) /dev/urandom >"$WORK/big/full-2025-11-27.tar"
}

generate_media() {
  local dir="$WORK/content/media" i src
  mkdir -p "$dir/photos/landscape" "$dir/avatars/users" "$dir/products" "$dir/videos" "$dir/uploads" "$dir/broken" "$dir/stories"
  local ff=(ffmpeg -hide_banner -loglevel error -y -f lavfi)
  local photos=("mandelbrot=size=1920x1080" "testsrc2=size=1600x900" "smptehdbars=size=1920x1080"
    "gradients=size=2400x1600:c0=0x1d4ed8:c1=0xf472b6:c2=0xfde047:seed=7" "cellauto=size=1280x960:rule=110"
    "life=size=1200x800:mold=10:ratio=0.4:death_color=0x0f172a:life_color=0x22c55e" "zoneplate=size=1600x1200"
    "colorspectrum=size=2000x1000")
  i=0
  for src in "${photos[@]}"; do
    i=$((i + 1))
    "${ff[@]}" -i "$src" -frames:v 1 -q:v 3 "$dir/photos/landscape/photo-$(printf %02d "$i").jpg"
  done
  "${ff[@]}" -i "mandelbrot=size=480x270" -frames:v 1 -q:v 5 "$dir/photos/landscape/photo-01-thumb.jpg"
  local avatars=("testsrc2=size=1024x1024" "mandelbrot=size=1024x1024:start_scale=0.5" "gradients=size=1024x1024:seed=3"
    "gradients=size=1024x1024:seed=11:type=radial" "rgbtestsrc=size=800x800" "colorchart=preset=reference:patch_size=128x128"
    "sierpinski=size=1024x1024" "cellauto=size=1024x1024:rule=30")
  i=1000
  for src in "${avatars[@]}"; do
    i=$((i + 1))
    "${ff[@]}" -i "$src" -frames:v 1 "$dir/avatars/users/u-$i.png"
  done
  local products=("smptehdbars=size=1200x1200" "testsrc2=size=1500x1000" "gradients=size=1200x1200:seed=21"
    "zoneplate=size=1000x1000" "colorspectrum=size=1600x1200:type=all")
  i=0
  for src in "${products[@]}"; do
    i=$((i + 1))
    "${ff[@]}" -i "$src" -frames:v 1 -q:v 4 "$dir/products/sku-$((4200 + i)).jpg"
  done
  for i in 1 2 3; do
    "${ff[@]}" -i "gradients=size=1280x720:seed=$((i * 5))" -frames:v 1 -q:v 4 "$dir/uploads/campaign-banner-$i.jpg"
  done
  "${ff[@]}" -i "testsrc2=size=720x1280" -frames:v 1 -q:v 4 "$dir/stories/story-2025-11-28.jpg"
  # A 6-second clip (H.264 + AAC) for posters and renditions.
  "${ff[@]}" -i "testsrc2=size=1280x720:rate=30:duration=6" -f lavfi -i "sine=frequency=440:duration=6" \
    -c:v libx264 -preset veryfast -pix_fmt yuv420p -c:a aac -shortest -movflags +faststart \
    "$dir/videos/product-teaser.mp4"
  # Not an image at all: its media job fails.
  head -c 40000 /dev/urandom >"$dir/broken/corrupt-avatar.jpg"
}

step_content() {
  generate_documents
  generate_media
}

# ---- archive node and backend ------------------------------------------------------------

setup_archive() {
  local status
  status=$(S3_BASE=$ARCHIVE_S3 s3 "$ARCHIVE_ROOT_KEY" "$ARCHIVE_ROOT_SECRET" PUT /primary-tier)
  [[ "$status" == 200 || "$status" == 409 ]] || die "creating primary-tier on the archive node -> $status $(<"$TMP/s3")"
  # Something of its own to look at in the archive node's console.
  status=$(S3_BASE=$ARCHIVE_S3 s3 "$ARCHIVE_ROOT_KEY" "$ARCHIVE_ROOT_SECRET" PUT /cold-exports)
  [[ "$status" == 200 || "$status" == 409 ]] || die "creating cold-exports -> $status"
  S3_BASE=$ARCHIVE_S3 s3 "$ARCHIVE_ROOT_KEY" "$ARCHIVE_ROOT_SECRET" PUT /cold-exports/README.md \
    --data-binary $'# Cold exports\n\nThis node stores the primary\'s GLACIER and DEEP_ARCHIVE data in bucket primary-tier.\n' \
    -H 'content-type: text/markdown' >/dev/null

  api GET /admin/v1/backends
  if jq -e '.backends[] | select(.name == "archive")' <<<"$API_BODY" >/dev/null; then
    log "backend archive is registered"
  else
    api_ok POST /admin/v1/backends "$(jq -nc --arg k "$ARCHIVE_ROOT_KEY" --arg s "$ARCHIVE_ROOT_SECRET" '{
      name: "archive", kind: "jafari", endpoint: "http://127.0.0.1:9300", region: "us-east-1",
      bucket: "primary-tier", prefix: "primary/", pathStyle: true, accessKey: $k, secretKey: $s,
      jurisdiction: "eu-archive", skipCheck: false}')"
    log "registered backend archive (127.0.0.1:9300, bucket primary-tier)"
  fi
  api_ok POST /admin/v1/backends/archive/check
}

# ---- buckets -------------------------------------------------------------------------------

create_buckets() {
  local bucket status
  for bucket in "${BUCKETS[@]}"; do
    status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" PUT "/$bucket")
    case "$status" in
      200) log "created bucket $bucket" ;;
      409) ;;
      *) die "CreateBucket $bucket -> $status $(<"$TMP/s3")" ;;
    esac
  done
}

configure_buckets() {
  local cfg="$WORK/config"
  mkdir -p "$cfg"
  local ro_key
  ro_key=$(key_field read-only accessKeyId)

  cat >"$cfg/cors-public-assets.json" <<'EOF'
{"CORSRules": [
  {"ID": "web-app", "AllowedOrigins": ["http://localhost:5173", "https://www.example.com"],
   "AllowedMethods": ["GET", "HEAD"], "AllowedHeaders": ["*"], "ExposeHeaders": ["ETag", "x-amz-version-id"],
   "MaxAgeSeconds": 3600},
  {"ID": "anyone-read", "AllowedOrigins": ["*"], "AllowedMethods": ["GET"], "MaxAgeSeconds": 600}
]}
EOF
  cat >"$cfg/cors-media.json" <<'EOF'
{"CORSRules": [
  {"ID": "browser-uploads", "AllowedOrigins": ["http://localhost:5173", "http://127.0.0.1:5173"],
   "AllowedMethods": ["GET", "PUT", "POST", "HEAD"], "AllowedHeaders": ["*"], "ExposeHeaders": ["ETag"],
   "MaxAgeSeconds": 3000}
]}
EOF
  cat >"$cfg/policy-public-assets.json" <<'EOF'
{"Version": "2012-10-17", "Statement": [
  {"Sid": "PublicReadOfPublicPrefix", "Effect": "Allow", "Principal": "*",
   "Action": ["s3:GetObject"], "Resource": ["arn:aws:s3:::public-assets/public/*"]},
  {"Sid": "BrandAssetsCannotBeDeleted", "Effect": "Deny", "Principal": "*",
   "Action": ["s3:DeleteObject"], "Resource": ["arn:aws:s3:::public-assets/brand/*"]}
]}
EOF
  jq -n --arg k "$ro_key" '{Version: "2012-10-17", Statement: [
    {Sid: "AnalyticsReaderMayNotReadInvoices", Effect: "Deny", Principal: {AWS: [$k]},
     Action: ["s3:GetObject"], Resource: ["arn:aws:s3:::invoices/*"]},
    {Sid: "NoDeletesOverPlainHttpFromOutside", Effect: "Deny", Principal: "*",
     Action: ["s3:DeleteObject"], Resource: ["arn:aws:s3:::invoices/*"],
     Condition: {NotIpAddress: {"aws:SourceIp": ["127.0.0.0/8", "::1/128"]}}}]}' >"$cfg/policy-invoices.json"
  cat >"$cfg/lifecycle-logs.json" <<'EOF'
{"Rules": [
  {"ID": "expire-app-logs-after-30-days", "Status": "Enabled", "Filter": {"Prefix": "app/"}, "Expiration": {"Days": 30}},
  {"ID": "expire-nginx-logs-after-90-days", "Status": "Enabled", "Filter": {"Prefix": "nginx/"}, "Expiration": {"Days": 90}},
  {"ID": "purge-tmp-now", "Status": "Enabled", "Filter": {"Prefix": "tmp/"}, "Expiration": {"Date": "2025-01-01T00:00:00Z"}},
  {"ID": "abort-stale-uploads", "Status": "Enabled", "Filter": {"Prefix": ""}, "AbortIncompleteMultipartUpload": {"DaysAfterInitiation": 7}}
]}
EOF
  cat >"$cfg/lifecycle-documents.json" <<'EOF'
{"Rules": [
  {"ID": "noncurrent-to-glacier-then-cleanup", "Status": "Enabled", "Filter": {"Prefix": ""},
   "NoncurrentVersionTransitions": [{"NoncurrentDays": 30, "StorageClass": "GLACIER"}],
   "NoncurrentVersionExpiration": {"NoncurrentDays": 365, "NewerNoncurrentVersions": 3}},
  {"ID": "clean-expired-delete-markers", "Status": "Enabled", "Filter": {"Prefix": "drafts/"},
   "Expiration": {"ExpiredObjectDeleteMarker": true}},
  {"ID": "datasets-to-infrequent-access", "Status": "Enabled", "Filter": {"Prefix": "datasets/"},
   "Transitions": [{"Days": 30, "StorageClass": "STANDARD_IA"}]}
]}
EOF
  cat >"$cfg/lifecycle-backups.json" <<'EOF'
{"Rules": [
  {"ID": "tier-down-database-dumps", "Status": "Enabled", "Filter": {"Prefix": "db/"},
   "Transitions": [{"Days": 30, "StorageClass": "STANDARD_IA"}, {"Days": 90, "StorageClass": "GLACIER"}],
   "Expiration": {"Days": 365}},
  {"ID": "legacy-dumps-to-glacier-now", "Status": "Enabled", "Filter": {"Prefix": "legacy/"},
   "Transitions": [{"Date": "2025-01-01T00:00:00Z", "StorageClass": "GLACIER"}]},
  {"ID": "abort-incomplete-multipart", "Status": "Enabled", "Filter": {"Prefix": ""},
   "AbortIncompleteMultipartUpload": {"DaysAfterInitiation": 3}}
]}
EOF
  cat >"$cfg/lifecycle-media.json" <<'EOF'
{"Rules": [
  {"ID": "stories-expire-after-a-day", "Status": "Enabled", "Filter": {"Prefix": "stories/"}, "Expiration": {"Days": 1}},
  {"ID": "temporary-tagged-objects", "Status": "Enabled",
   "Filter": {"Tag": {"Key": "retention", "Value": "temporary"}}, "Expiration": {"Days": 7}},
  {"ID": "old-renders-cleanup", "Status": "Enabled", "Filter": {"Prefix": ""},
   "NoncurrentVersionExpiration": {"NoncurrentDays": 30}}
]}
EOF

  cat >"$WORK/configure-buckets.sh" <<'EOF'
aws s3api put-bucket-versioning --bucket documents --versioning-configuration Status=Enabled
aws s3api put-bucket-versioning --bucket media --versioning-configuration Status=Enabled
aws s3api put-bucket-cors --bucket public-assets --cors-configuration file://config/cors-public-assets.json
aws s3api put-bucket-cors --bucket media --cors-configuration file://config/cors-media.json
aws s3api put-bucket-policy --bucket public-assets --policy file://config/policy-public-assets.json
aws s3api put-bucket-policy --bucket invoices --policy file://config/policy-invoices.json
aws s3api put-bucket-lifecycle-configuration --bucket logs --lifecycle-configuration file://config/lifecycle-logs.json
aws s3api put-bucket-lifecycle-configuration --bucket documents --lifecycle-configuration file://config/lifecycle-documents.json
aws s3api put-bucket-lifecycle-configuration --bucket backups --lifecycle-configuration file://config/lifecycle-backups.json
aws s3api put-bucket-lifecycle-configuration --bucket media --lifecycle-configuration file://config/lifecycle-media.json
EOF
  # backups: versioned first (dumps get versions), then suspended (step_backups).
  [[ -f "$STATE/objects-backups" ]] ||
    echo "aws s3api put-bucket-versioning --bucket backups --versioning-configuration Status=Enabled" >>"$WORK/configure-buckets.sh"
  aws_script "$WORK/configure-buckets.sh"
  log "versioning, CORS, policies and lifecycle rules applied"
}

# ---- access keys, users, roles ---------------------------------------------------------------

# ensure_key NAME ROLE DESCRIPTION [SCOPE_JSON]
ensure_key() {
  local name=$1 role=$2 description=$3 scope=${4:-null} id
  id=$(key_field "$name" accessKeyId)
  if [[ -n "$id" ]]; then
    api GET /admin/v1/access-keys
    if jq -e --arg id "$id" '.accessKeys[] | select(.accessKeyId == $id)' <<<"$API_BODY" >/dev/null; then
      return
    fi
  fi
  api_ok POST /admin/v1/access-keys "$(jq -nc --arg r "$role" --arg d "$description" --argjson s "$scope" \
    '{role: $r, description: $d} + (if $s == null then {} else {bucketScope: $s} end)')"
  jq --arg n "$name" --argjson k "$(jq -c '{accessKeyId, secretAccessKey, role}' <<<"$API_BODY")" \
    --arg d "$description" '.[$n] = ($k + {description: $d})' "$KEYS_FILE" >"$TMP/keys" && mv "$TMP/keys" "$KEYS_FILE"
  log "access key $name: $(key_field "$name" accessKeyId) ($role)"
}

setup_keys() {
  ensure_key owner owner "Ops automation (Terraform, owner)"
  ensure_key read-write read-write "Web application backend"
  ensure_key read-only read-only "Analytics reader (BI dashboards)"
  ensure_key media-uploader read-write "Mobile app media uploader (media, public-assets only)" '["media","public-assets"]'
  ensure_key legacy read-write "Legacy integration (disabled)"
  api_ok PATCH "/admin/v1/access-keys/$(key_field legacy accessKeyId)" '{"status":"disabled"}'
}

setup_roles_and_users() {
  local role_doc
  role_doc=$(jq -nc '{description: "Edits media: reads the media bucket, writes and deletes under uploads/; can view the console",
    permissions: [
      {action: "s3:ListBucket", bucket: "media"},
      {action: "s3:GetObject", bucket: "media"},
      {action: "s3:PutObject", bucket: "media", prefix: "uploads/"},
      {action: "s3:DeleteObject", bucket: "media", prefix: "uploads/"},
      {action: "admin:Read"}]}')
  api GET /admin/v1/roles/media-editor
  if [[ "$API_STATUS" == 200 ]]; then
    api_ok PUT /admin/v1/roles/media-editor "$role_doc"
  else
    api_ok POST /admin/v1/roles "$(jq -c '. + {name: "media-editor"}' <<<"$role_doc")"
  fi
  role_doc=$(jq -nc '{name: "backup-operator", description: "Runs maintenance and reads backups",
    permissions: [{action: "admin:Read"}, {action: "admin:RunMaintenance"},
      {action: "s3:Get*", bucket: "backups"}, {action: "s3:List*", bucket: "backups"}]}')
  api_ok POST /admin/v1/roles "$role_doc" 409

  local user
  while IFS='|' read -r user display roles; do
    api_ok POST /admin/v1/users "$(jq -nc --arg u "$user" --arg d "$display" --arg p "$DEMO_PASSWORD" \
      --argjson r "$roles" '{username: $u, displayName: $d, password: $p, roles: $r}')" 409
  done <<'EOF'
operator|Olga Petrova (operations)|["operator"]
auditor|Arthur Brooks (compliance)|["auditor"]
viewer|Vera Novak (support)|["viewer"]
maria|Maria Garcia (media team)|["viewer"]
backup-bot|Nightly backup verifier|["backup-operator"]
contractor|Former contractor (disabled)|["viewer"]
EOF
  api_ok PATCH /admin/v1/users/contractor '{"disabled":true}'

  ensure_binding media-editor admin-user maria
  ensure_binding media-editor access-key "$(key_field media-uploader accessKeyId)"
  ensure_binding media-editor oidc-group jafari-media
  ensure_binding operator oidc-user alice
  ensure_binding auditor oidc-group jafari-compliance
}

ensure_binding() {
  local role=$1 kind=$2 id=$3
  api_ok GET "/admin/v1/bindings?role=$role&principalKind=$kind&principalId=$id"
  if jq -e '.bindings | length > 0' <<<"$API_BODY" >/dev/null; then
    return
  fi
  api_ok POST /admin/v1/bindings "$(jq -nc --arg r "$role" --arg k "$kind" --arg i "$id" \
    '{role: $r, principalKind: $k, principalId: $i}')"
}

# ---- intents --------------------------------------------------------------------------------

step_intents() {
  api_ok PUT /admin/v1/intents/product-photo '{
    "description": "Shop product photos: card and zoom renditions, placeholders",
    "accept": {"contentTypes": ["image/*"], "maxBytes": 20971520},
    "image": {"variants": [
      {"name": "card", "width": 300, "height": 200, "fit": "cover", "format": "webp", "quality": 80},
      {"name": "zoom", "width": 1400, "fit": "inside", "format": "webp"},
      {"name": "zoom-avif", "width": 1400, "fit": "inside", "format": "avif"}],
      "placeholders": true},
    "cacheControl": "public, max-age=31536000, immutable"}'
  api_ok PUT /admin/v1/intents/avatar '{
    "description": "Profile pictures v1: adds a 32 px icon and a JPEG fallback",
    "accept": {"contentTypes": ["image/*"], "maxBytes": 20971520},
    "image": {"variants": [
      {"name": "s32", "width": 32, "height": 32, "fit": "cover", "format": "webp"},
      {"name": "s64", "width": 64, "height": 64, "fit": "cover", "format": "webp"},
      {"name": "s128", "width": 128, "height": 128, "fit": "cover", "format": "webp"},
      {"name": "s256", "width": 256, "height": 256, "fit": "cover", "format": "webp"},
      {"name": "s256-avif", "width": 256, "height": 256, "fit": "cover", "format": "avif"},
      {"name": "s256-jpeg", "width": 256, "height": 256, "fit": "cover", "format": "jpeg"},
      {"name": "s512", "width": 512, "height": 512, "fit": "cover", "format": "webp"}],
      "placeholders": true},
    "cacheControl": "public, max-age=31536000, immutable"}'
  api_ok PUT /admin/v1/intents/invoice-pdf '{
    "description": "Invoices: stored as is, never derived, kept out of shared caches",
    "accept": {"contentTypes": ["application/json", "application/pdf", "text/csv"], "maxBytes": 10485760},
    "cacheControl": "private, no-store",
    "noDerivatives": true}'
}

# ---- objects -------------------------------------------------------------------------------

step_documents() {
  local c="$WORK/content" f key
  # Bulk upload of the plain documents.
  aws_root s3 cp --recursive --only-show-errors /work/content/contracts s3://documents/contracts \
    --metadata department=legal,classification=confidential
  aws_root s3 cp --recursive --only-show-errors /work/content/meeting-notes s3://documents/meeting-notes \
    --metadata department=engineering
  aws_root s3 cp --recursive --only-show-errors /work/content/reports s3://documents/reports \
    --metadata department=finance
  aws_root s3 cp --recursive --only-show-errors /work/content/hr s3://documents/hr --metadata department=hr
  aws_root s3 cp --recursive --only-show-errors /work/content/specs s3://documents/specs
  # Tags and per-object metadata.
  for f in "$c"/datasets/*.json; do
    put "$f" documents "datasets/$(basename "$f")" -H 'x-amz-tagging: source=telemetry&pii=false' \
      -H 'x-amz-meta-pipeline: nightly-export'
  done
  put "$c/contracts/2024/acme-master-services-agreement.md" documents contracts/2024/acme-master-services-agreement.md \
    -H 'x-amz-tagging: customer=acme&confidentiality=internal&signed=true' \
    -H 'x-amz-meta-author: legal@jafari.example' -H 'x-amz-meta-reviewed-by: Arthur Brooks'
  # STANDARD_IA: kept locally, reported as infrequent access.
  for f in "$c"/archive/2023/*.md; do
    put "$f" documents "archive/2023/$(basename "$f")" -H 'x-amz-storage-class: STANDARD_IA' \
      -H 'x-amz-tagging: retention=7y'
  done
  # Three versions of one key, and a draft that ends with a delete marker.
  for f in 1 2 3; do
    put "$c/versions/acme-order-form.v$f.md" documents contracts/2024/acme-order-form.md \
      -H "x-amz-meta-revision: $f"
  done
  put "$c/versions/old-proposal.v1.md" documents drafts/old-proposal.md
  put "$c/versions/old-proposal.v2.md" documents drafts/old-proposal.md
  key=$(s3 "$ROOT_KEY" "$ROOT_SECRET" DELETE /documents/drafts/old-proposal.md)
  [[ "$key" == 204 ]] || die "DeleteObject drafts/old-proposal.md -> $key"
}

step_invoices() {
  local f rel status tags
  while IFS= read -r f; do
    rel=${f#"$WORK/content/invoices/"}
    if [[ "$f" == *.json ]]; then
      status=$(jq -r .status "$f")
      tags="status=$status&year=${rel%%/*}"
      put "$f" invoices "$rel" -H "x-jafari-intent: invoice-pdf" -H "x-amz-tagging: $tags" \
        -H "x-amz-meta-customer: $(jq -r '.customer.country + "-" + (.customer.vatId | gsub("[^A-Za-z0-9]"; ""))' "$f")" \
        -H "x-amz-meta-total: $(jq -r '"\(.total) \(.currency)"' "$f")"
    else
      put "$f" invoices "$rel" -H 'x-amz-tagging: kind=ledger'
    fi
  done < <(find "$WORK/content/invoices" -type f | sort)
}

step_media() {
  local m="$WORK/content/media" f
  for f in "$m"/photos/landscape/photo-0?.jpg; do
    put "$f" media "photos/landscape/$(basename "$f")" -H 'x-jafari-intent: social-feed' \
      -H 'x-amz-meta-photographer: Studio North' -H 'x-amz-tagging: campaign=autumn-2025'
  done
  put "$m/photos/landscape/photo-01-thumb.jpg" media photos/landscape/photo-01-thumb.jpg
  for f in "$m"/avatars/users/*.png; do
    put "$f" media "avatars/users/$(basename "$f")" -H 'x-jafari-intent: avatar'
  done
  for f in "$m"/products/*.jpg; do
    put "$f" media "products/$(basename "$f")" -H 'x-jafari-intent: product-photo' \
      -H "x-amz-meta-sku: $(basename "$f" .jpg)"
  done
  for f in "$m"/uploads/*.jpg; do
    put "$f" media "uploads/$(basename "$f")" -H 'x-amz-tagging: retention=temporary'
  done
  put "$m/stories/story-2025-11-28.jpg" media stories/story-2025-11-28.jpg -H 'x-jafari-intent: story'
  put "$m/videos/product-teaser.mp4" media videos/product-teaser.mp4 -H 'x-jafari-intent: social-feed' \
    -H 'x-amz-meta-duration: 6s'
  # Garbage bytes declared as JPEG: the media job fails.
  put "$m/broken/corrupt-avatar.jpg" media avatars/users/u-9999-corrupt.jpg -H 'x-jafari-intent: avatar'
  # A second version of an avatar.
  put "$m/avatars/users/u-1003.png" media avatars/users/u-1001.png -H 'x-jafari-intent: avatar' \
    -H 'x-amz-meta-note: replaced by the user'
}

step_public_assets() {
  aws_root s3 cp --recursive --only-show-errors /work/content/public-assets s3://public-assets \
    --cache-control "public, max-age=86400"
}

step_logs() {
  aws_root s3 cp --recursive --only-show-errors /work/content/logs s3://logs
}

step_backups() {
  local f
  for f in "$WORK"/content/backups/db/*.sql; do
    put "$f" backups "db/$(basename "$f")" -H 'x-amz-meta-database: orders' -H 'x-amz-tagging: env=production'
  done
  # Two versions of the newest dump while versioning is on, then suspend it.
  put "$WORK/content/backups/db/postgres-2025-11-26.sql" backups db/postgres-2025-11-27.sql \
    -H 'x-amz-meta-database: orders' -H 'x-amz-meta-note: re-run after a failed checksum'
  put "$WORK/content/backups/db/postgres-2025-11-21.sql" backups legacy/postgres-2023-final.sql \
    -H 'x-amz-meta-database: legacy-crm'
  put "$WORK/content/backups/db/postgres-2025-11-22.sql" backups legacy/postgres-2022-final.sql \
    -H 'x-amz-meta-database: legacy-crm'

  log "multipart upload of a 64 MiB object, UploadPartCopy, an unfinished upload"
  cat >"$WORK/multipart.sh" <<'EOF'
aws s3 cp --only-show-errors big/full-2025-11-27.tar s3://backups/db/full-2025-11-27.tar \
  --metadata database=orders,kind=full --storage-class STANDARD
# UploadPartCopy: assemble a copy from two ranges of the object above.
id=$(aws s3api create-multipart-upload --bucket backups --key db/full-2025-11-27-copy.tar --query UploadId --output text)
e1=$(aws s3api upload-part-copy --bucket backups --key db/full-2025-11-27-copy.tar --upload-id "$id" --part-number 1 \
  --copy-source backups/db/full-2025-11-27.tar --copy-source-range bytes=0-33554431 --query CopyPartResult.ETag --output text)
e2=$(aws s3api upload-part-copy --bucket backups --key db/full-2025-11-27-copy.tar --upload-id "$id" --part-number 2 \
  --copy-source backups/db/full-2025-11-27.tar --copy-source-range bytes=33554432-67108863 --query CopyPartResult.ETag --output text)
aws s3api complete-multipart-upload --bucket backups --key db/full-2025-11-27-copy.tar --upload-id "$id" \
  --multipart-upload "{\"Parts\":[{\"ETag\":$e1,\"PartNumber\":1},{\"ETag\":$e2,\"PartNumber\":2}]}" >/dev/null
# An upload that is never completed (lifecycle aborts such uploads).
head -c 5242880 big/full-2025-11-27.tar >/tmp/part1
id=$(aws s3api create-multipart-upload --bucket backups --key db/interrupted-2025-11-28.tar --query UploadId --output text)
aws s3api upload-part --bucket backups --key db/interrupted-2025-11-28.tar --upload-id "$id" --part-number 1 --body /tmp/part1 >/dev/null
aws s3api put-bucket-versioning --bucket backups --versioning-configuration Status=Suspended
EOF
  aws_script "$WORK/multipart.sh"
}

step_archive_classes() {
  local f
  for f in "$WORK"/content/archive-2024/glacier/*; do
    put "$f" archive-2024 "glacier/$(basename "$f")" -H 'x-amz-storage-class: GLACIER' -H 'x-amz-tagging: year=2024'
  done
  for f in "$WORK"/content/archive-2024/deep-archive/*.tar.gz; do
    put "$f" archive-2024 "deep-archive/$(basename "$f")" -H 'x-amz-storage-class: DEEP_ARCHIVE' \
      -H 'x-amz-meta-retention: 10y'
  done
  # The same file in STANDARD next to its archived copies.
  put "$WORK/content/archive-2024/glacier/README.md" archive-2024 README.md
}

tiered() {
  local key
  for key in glacier/ledger-2024-h1.csv glacier/web-analytics-2024-full.csv deep-archive/cctv-2023.tar.gz; do
    api GET "/admin/v1/buckets/archive-2024/object?key=$key"
    jq -e '[.segments[].locations[].location] | any(startswith("backend:"))' <<<"$API_BODY" >/dev/null 2>&1 ||
      return 1
  done
}

step_restore() {
  wait_for 90 "tiering of GLACIER/DEEP_ARCHIVE objects to the archive node" tiered
  aws_root s3api restore-object --bucket archive-2024 --key deep-archive/ledger-2023.tar.gz \
    --restore-request '{"Days": 7, "GlacierJobParameters": {"Tier": "Expedited"}}'
  log "RestoreObject issued for archive-2024/deep-archive/ledger-2023.tar.gz (the others stay archived)"
}

# ---- JTP: relations, delta, resumable -----------------------------------------------------------

relation() { # SOURCE_BUCKET SOURCE_KEY RELATION TARGET_BUCKET TARGET_KEY
  jtp PUT "/jtp/v1/relations/$1/$2" "$(jq -nc --arg r "$3" --arg b "$4" --arg k "$5" \
    '{relation: $r, target: {bucket: $b, key: $k}, metadata: {seededBy: "dev-seed"}}')" >/dev/null
}

step_relations() {
  relation media photos/landscape/photo-01-thumb.jpg thumbnail_of media photos/landscape/photo-01.jpg
  relation documents contracts/2024/acme-order-form.md part_of documents contracts/2024/acme-master-services-agreement.md
  relation documents contracts/2025/stark-logistics-dpa.md references documents contracts/2024/acme-master-services-agreement.md
  relation invoices 2024/03/ledger-2024-03.csv references documents reports/2025/q1-financial-report.md
  relation documents reports/data/kpi-2025-q1.csv attachment_of documents reports/2025/q1-financial-report.md
  relation documents reports/data/kpi-2025-q2.csv attachment_of documents reports/2025/q2-financial-report.md
  relation documents reports/2025/q2-financial-report.md related_to documents reports/2025/q1-financial-report.md
  relation media products/sku-4201.jpg related_to media products/sku-4202.jpg
  relation backups db/full-2025-11-27-copy.tar derived_from backups db/full-2025-11-27.tar
}

step_delta_and_resumable() {
  cat >"$WORK/jtp-demo.mjs" <<EOF
import { JafariClient } from '$SOURCE_ROOT/sdks/js/src/index.js';

const jafari = new JafariClient({ endpoint: '$S3', accessKey: '$ROOT_KEY', secretKey: '$ROOT_SECRET' });

// A ~6 MB CSV: several content-defined chunks.
let seed = 42;
const rand = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const rows = ['timestamp,device,temperature,humidity,battery'];
for (let i = 0; i < 120000; i++) {
  rows.push(\`2025-11-\${String(1 + (i % 28)).padStart(2, '0')}T\${String(i % 24).padStart(2, '0')}:00:00Z,dev-\${i % 97},\${(18 + rand() * 9).toFixed(2)},\${(30 + rand() * 40).toFixed(1)},\${(rand() * 100).toFixed(0)}\`);
}
const enc = new TextEncoder();
const v1 = enc.encode(rows.join('\n') + '\n');
rows.splice(60000, 0, '2025-11-15T12:00:00Z,dev-calibration,21.00,45.0,100');
const v2 = enc.encode(rows.join('\n') + '\n');

const show = (label, r) => console.log(\`\${label}: sent \${r.uploadedChunks}/\${r.chunks} chunks, \${r.uploadedBytes} bytes\`);
show('delta v1', await jafari.uploadDelta('documents', 'datasets/sensor-telemetry-2025-11.csv', v1, { contentType: 'text/csv', metadata: { source: 'iot-gateway' } }));
show('delta v2 (one inserted row)', await jafari.uploadDelta('documents', 'datasets/sensor-telemetry-2025-11.csv', v2, { contentType: 'text/csv', metadata: { source: 'iot-gateway' } }));
show('delta copy into backups (dedup)', await jafari.uploadDelta('backups', 'datasets/sensor-telemetry-2025-11.csv', v2, { contentType: 'text/csv' }));
const back = await jafari.downloadDelta('documents', 'datasets/sensor-telemetry-2025-11.csv', v1);
console.log(\`delta download: fetched \${back.fetchedBytes} bytes, reused \${back.reusedBytes}\`);

// Resumable upload: two parts now, the rest after a "reconnect".
const video = new Uint8Array(20 * 1024 * 1024);
for (let i = 0; i < video.length; i++) video[i] = (i * 31 + (i >> 12)) & 0xff;
const up = await jafari.resumable('media', 'videos/raw/interview-take-3.mov', { contentType: 'video/quicktime' });
await up.part(1, video.subarray(0, up.partSize));
const resumed = jafari.resume(up.id, up.partSize);
console.log('resumable: received parts before resume', await resumed.received());
const done = await resumed.upload(video);
console.log(\`resumable: completed \${done.key} (\${done.size} bytes)\`);

// A session that is never finished.
const stale = await jafari.resumable('backups', 'db/abandoned-session.bin', { contentType: 'application/octet-stream' });
await stale.part(1, video.subarray(0, 1024 * 1024));
console.log('resumable: left session', stale.id, 'open');
EOF
  node "$WORK/jtp-demo.mjs"
}

# ---- settings: quotas, residency, encryption, migration -----------------------------------------

step_quotas_and_residency() {
  local usage objects bytes tenant
  api_ok GET /admin/v1/usage
  usage=$API_BODY
  objects=$(jq '[.buckets[] | select(.name == "public-assets")][0].objects' <<<"$usage")
  bytes=$(jq '[.buckets[] | select(.name == "public-assets")][0].bytes' <<<"$usage")
  # Close to full: two more objects or ~6 % more bytes.
  api_ok PUT /admin/v1/buckets/public-assets/quota \
    "$(jq -nc --argjson o "$((objects + 2))" --argjson b "$((bytes * 106 / 100))" '{maxBytes: $b, maxObjects: $o}')"
  api_ok PUT /admin/v1/buckets/media/quota '{"maxBytes": 2147483648, "maxObjects": null}'
  tenant=$(jq -r '.tenants[0].id' <<<"$usage")
  api_ok PUT "/admin/v1/tenants/$tenant/quota" '{"maxBytes": 10737418240, "maxObjects": 50000}'
  api_ok PUT /admin/v1/buckets/invoices/residency '{"allowed": ["local"]}'
  log "quotas: public-assets near full, media 2 GiB, tenant $tenant 10 GiB; invoices must stay in jurisdiction local"
}

# Rotated half-way through the uploads. The admin API re-wraps up to 10,000
# data keys right away, so afterwards every blob is under KEK local:2.
step_rotate_kek() {
  api_ok POST /admin/v1/encryption/rotate
  log "KEK rotated: $(jq -c . <<<"$API_BODY")"
}

migration_done() {
  api GET "/admin/v1/migrations/$MIGRATION_ID"
  local state
  state=$(jq -r .state <<<"$API_BODY")
  [[ "$state" == completed || "$state" == failed || "$state" == cancelled ]]
}

step_migration() {
  api_ok POST /admin/v1/migrations '{"bucket": "logs", "prefix": "", "backend": "archive", "mode": "copy"}'
  MIGRATION_ID=$(jq -r .id <<<"$API_BODY")
  log "copy migration $MIGRATION_ID of bucket logs to backend archive"
  wait_for 180 "migration $MIGRATION_ID" migration_done
  log "migration: $(jq -c '{state, objects, blobs, bytes, skipped, error}' <<<"$API_BODY")"
  # Residency in action: invoices may not leave jurisdiction "local".
  api POST /admin/v1/migrations '{"bucket": "invoices", "prefix": "2024/", "backend": "archive", "mode": "move"}'
  log "move of invoices to the archive (residency local only) -> $API_STATUS $(jq -c '.error // .state // .' <<<"$API_BODY" 2>/dev/null || echo "$API_BODY")"
}

# ---- maintenance, cache, failures, STS -------------------------------------------------------------

step_maintenance() {
  local at
  at=$(date -u -d '+400 days' +%Y-%m-%dT00:00:00Z)
  for bucket in logs documents backups media; do
    api_ok POST "/admin/v1/buckets/$bucket/lifecycle/run?dryRun=true&at=$at"
    log "lifecycle dry run $bucket at $at: $(jq -c 'del(.actions) + {actions: (.actions | length)}' <<<"$API_BODY" 2>/dev/null || echo "$API_BODY")"
  done
  for bucket in logs backups; do
    api_ok POST "/admin/v1/buckets/$bucket/lifecycle/run?dryRun=false"
    log "lifecycle run $bucket: $(jq -c 'del(.actions)' <<<"$API_BODY" 2>/dev/null || echo "$API_BODY")"
  done
  api_ok POST /admin/v1/search/reindex
  log "search reindex: $(jq -c . <<<"$API_BODY")"
  api_ok POST /admin/v1/reconcile
  log "reconciliation: $(jq -c . <<<"$API_BODY" | cut -c1-200)"
  log "integrity scrub (jafari-storage verify)"
  JAFARI_STAND_ROOT=$STAND_ROOT "$SCRIPT_DIR/dev-stand.sh" cli primary verify 2>&1 | tail -n 5 || warn "verify failed"
}

step_cache_reads() {
  local key i
  for i in 1 2 3; do
    for key in glacier/ledger-2024-h1.csv glacier/audit-trail-2024.csv glacier/web-analytics-2024-full.csv \
      deep-archive/ledger-2023.tar.gz; do
      s3 "$ROOT_KEY" "$ROOT_SECRET" GET "/archive-2024/$key" >/dev/null
    done
    for key in photos/landscape/photo-01.jpg avatars/users/u-1002.png; do
      s3 "$ROOT_KEY" "$ROOT_SECRET" GET "/media/$key" >/dev/null
    done
    s3 "$ROOT_KEY" "$ROOT_SECRET" GET "/public-assets/public/css/site.css" >/dev/null
  done
  api_ok GET /admin/v1/cache
  log "cache: $(jq -c '{l1: {hits: .l1.hits, misses: .l1.misses}, l2: {hits: .l2.hits, misses: .l2.misses, entries: .l2.entries}}' <<<"$API_BODY")"
}

# Always run: failed and denied requests so the audit log has every outcome.
failures() {
  local ro_id ro_secret mu_id mu_secret legacy_id legacy_secret status
  ro_id=$(key_field read-only accessKeyId)
  ro_secret=$(key_field read-only secretAccessKey)
  mu_id=$(key_field media-uploader accessKeyId)
  mu_secret=$(key_field media-uploader secretAccessKey)
  legacy_id=$(key_field legacy accessKeyId)
  legacy_secret=$(key_field legacy secretAccessKey)
  echo "rejected write" >"$TMP/denied.txt"
  report() { log "  $1 -> $2 $(grep -o '<Code>[^<]*' "$TMP/s3" | head -1 | cut -c7-)"; }
  status=$(s3 "$ROOT_KEY" "wrong-secret-0000000000000000000000000000" GET /documents)
  report "wrong secret" "$status"
  status=$(s3 JSUNKNOWNKEY00000000 "nope-nope-nope-nope-nope" GET /)
  report "unknown access key" "$status"
  status=$(s3 "$ro_id" "$ro_secret" PUT /documents/should-not-exist.txt -T "$TMP/denied.txt")
  report "read-only key writes" "$status"
  status=$(s3 "$ro_id" "$ro_secret" GET /invoices/2024/01/ledger-2024-01.csv)
  report "read-only key reads invoices (bucket policy Deny)" "$status"
  status=$(s3 "$mu_id" "$mu_secret" GET "/invoices?list-type=2")
  report "bucket-scoped key lists invoices" "$status"
  status=$(s3 "$legacy_id" "$legacy_secret" GET /)
  report "disabled key" "$status"
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" GET /archive-2024/deep-archive/cctv-2023.tar.gz)
  report "GET of a DEEP_ARCHIVE object that is not restored" "$status"
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" DELETE /public-assets/brand/logo.svg)
  report "delete a brand asset (bucket policy Deny)" "$status"
  head -c 300000 /dev/urandom >"$TMP/big.bin"
  status=$(s3 "$ROOT_KEY" "$ROOT_SECRET" PUT /public-assets/public/video/too-big.bin -T "$TMP/big.bin")
  report "upload over the public-assets quota" "$status"
  status=$(curl -s -o "$TMP/s3" -w '%{http_code}' "$S3/public-assets/public/index.html")
  log "  anonymous read of public-assets/public/index.html -> $status"
  status=$(curl -s -o "$TMP/s3" -w '%{http_code}' "$S3/public-assets/brand/logo.svg")
  log "  anonymous read of public-assets/brand/logo.svg -> $status"
  status=$(curl -s -o /dev/null -w '%{http_code}' -X POST -H 'content-type: application/json' \
    -d '{"username":"operator","password":"definitely-wrong-password"}' "$ADMIN/admin/v1/auth/login")
  log "  console sign-in with a wrong password -> $status"
  status=$(curl -s -o /dev/null -w '%{http_code}' -H 'Authorization: Bearer not-the-admin-token' "$ADMIN/admin/v1/info")
  log "  admin API with a wrong token -> $status"
  # Successful sign-ins of the demo users, so "last sign-in" is filled.
  local user
  for user in operator auditor viewer maria; do
    curl -s -o /dev/null -X POST -H 'content-type: application/json' \
      -d "$(jq -nc --arg u "$user" --arg p "$DEMO_PASSWORD" '{username: $u, password: $p}')" "$ADMIN/admin/v1/auth/login"
  done
}

STS_SUMMARY="(OIDC mock not running: no STS session)"
sts_session() {
  [[ "$OIDC" == 1 ]] || return 0
  local token xml ak sk st status
  token=$(curl -s "$OIDC_ISSUER/token" -d grant_type=client_credentials -d client_id=ci -d client_secret=ci \
    -d scope=jafari-sts | jq -r .access_token)
  xml=$(curl -s "$S3/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=media-editor&RoleSessionName=seed-ci-run&DurationSeconds=43200&WebIdentityToken=$token")
  ak=$(sed -n 's:.*<AccessKeyId>\([^<]*\)</AccessKeyId>.*:\1:p' <<<"$xml")
  sk=$(sed -n 's:.*<SecretAccessKey>\([^<]*\)</SecretAccessKey>.*:\1:p' <<<"$xml")
  st=$(sed -n 's:.*<SessionToken>\([^<]*\)</SessionToken>.*:\1:p' <<<"$xml")
  if [[ -z "$ak" ]]; then
    warn "AssumeRoleWithWebIdentity failed: $xml"
    return 0
  fi
  status=$(s3 "$ak" "$sk" GET "/media?list-type=2&prefix=uploads/" -H "x-amz-security-token: $st")
  log "STS session $ak (role media-editor, 12 h): list media/uploads/ -> $status"
  status=$(s3 "$ak" "$sk" GET "/documents?list-type=2" -H "x-amz-security-token: $st")
  log "STS session outside its role: list documents -> $status"
  STS_SUMMARY="session $ak (media-editor) valid 12 h; SecretAccessKey $sk; SessionToken in .dev-stand/sts-session.txt"
  printf 'AWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\nAWS_SESSION_TOKEN=%s\n' "$ak" "$sk" "$st" >"$STAND_DIR/sts-session.txt"
}

# No job runs and none is due (an intent's expire job waits for days).
jobs_settled() {
  api GET "/admin/v1/jobs?state=running&limit=1"
  jq -e '.jobs | length == 0' <<<"$API_BODY" >/dev/null 2>&1 || return 1
  api GET "/admin/v1/jobs?state=pending&limit=500"
  jq -e '[.jobs[].notBefore | .[0:19] + "Z" | fromdateiso8601] | all(. > now)' <<<"$API_BODY" >/dev/null 2>&1
}

# ---- summary ---------------------------------------------------------------------------------

summary() {
  local presigned_logo presigned_photo
  presigned_logo=$(aws_root s3 presign s3://public-assets/brand/logo.svg --expires-in 604800 | tr -d '\r')
  presigned_photo=$(aws_root s3 presign s3://media/photos/landscape/photo-03.jpg --expires-in 604800 | tr -d '\r')
  {
    echo "console users (password $DEMO_PASSWORD unless noted):"
    echo "  admin       / jafari-admin-2026   role admin (bootstrap)"
    echo "  operator    role operator"
    echo "  auditor     role auditor"
    echo "  viewer      role viewer"
    echo "  maria       role viewer + binding media-editor"
    echo "  backup-bot  custom role backup-operator"
    echo "  contractor  viewer, DISABLED"
    echo "access keys (S3 / JTP, region us-east-1):"
    echo "  root            JSDEVROOT00000000001 / $ROOT_SECRET   (owner, bootstrap)"
    jq -r 'to_entries[] | "  \(.key | . + " " * (15 - length)) \(.value.accessKeyId) / \(.value.secretAccessKey)   (\(.value.role); \(.value.description))"' "$KEYS_FILE"
    echo "  archive node    $ARCHIVE_ROOT_KEY / $ARCHIVE_ROOT_SECRET   (owner on 127.0.0.1:9300)"
  } >"$CREDS_FILE"

  api GET /admin/v1/usage
  local usage=$API_BODY
  api GET /admin/v1/jobs
  local jobs=$API_BODY

  cat <<EOF

================================================================================
 Jafari Storage demo stand — seeded
================================================================================
 Console   http://127.0.0.1:9001/console/   (archive node: http://127.0.0.1:9301/console/)
 S3 / JTP  http://127.0.0.1:9000           region us-east-1, path-style
 Admin API http://127.0.0.1:9001/admin/v1   Authorization: Bearer $ADMIN_TOKEN
 SSO       "Mock SSO (dev)" on the sign-in page: any username; optional claims,
           e.g. {"groups":["jafari-auditors"]} (default group jafari-admins → admin;
           jafari-operators → operator, jafari-media → media-editor, user alice → operator)

$(sed 's/^/ /' "$CREDS_FILE")

 Buckets (objects / bytes):
$(jq -r '.buckets[] | "   \(.name | . + " " * (14 - length)) \(.objects) objects, \(.bytes) bytes\(if .quota then "  quota \(.quota)" else "" end)"' <<<"$usage")
 Media jobs: $(jq -c '.counts' <<<"$jobs")
 STS: $STS_SUMMARY

 Try:
   presigned (7 days):  $presigned_logo
                        $presigned_photo
   public (anonymous):  $S3/public-assets/public/index.html
   media manifest:      curl --aws-sigv4 aws:amz:us-east-1:s3 --user $ROOT_KEY:$ROOT_SECRET \\
                          $S3/jtp/v1/manifests/media/avatars/users/u-1002.png
   adaptive delivery:   .../jtp/v1/delivery/media/photos/landscape/photo-02.jpg?w=320&explain=true
   restore:             archive-2024/deep-archive/ledger-2023.tar.gz is restored; cctv-2023 and
                        mailboxes-2023 are not (GET answers 403 InvalidObjectState). Restore one:
                        aws s3api restore-object --bucket archive-2024 --key deep-archive/cctv-2023.tar.gz \\
                          --restore-request '{"Days":3}'
   search:              console → Search, e.g. "invoice ACME", "миграция архива", "liability cap"
   STS token:           TOKEN=\$(curl -s $OIDC_ISSUER/token -d grant_type=client_credentials \\
                          -d client_id=ci -d client_secret=ci | jq -r .access_token)
                        curl "$S3/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=media-editor&RoleSessionName=me&WebIdentityToken=\$TOKEN"
   cluster stand:       scripts/dev-stand.sh cluster-start   (consoles 9401/9411/9421)
 Credentials are also in $CREDS_FILE
EOF
}

main() {
  preflight
  step content step_content
  setup_archive
  create_buckets
  setup_keys
  setup_roles_and_users
  configure_buckets
  step intents step_intents
  step objects-documents step_documents
  step objects-invoices step_invoices
  step objects-media step_media
  step rotate-kek step_rotate_kek
  step objects-public-assets step_public_assets
  step objects-logs step_logs
  step objects-backups step_backups
  step objects-archive-classes step_archive_classes
  step relations step_relations
  step delta-and-resumable step_delta_and_resumable
  step quotas-and-residency step_quotas_and_residency
  step restore step_restore
  step migration step_migration
  log "== waiting for media jobs"
  wait_for 240 "media jobs" jobs_settled
  step maintenance step_maintenance
  step_cache_reads
  log "== denied and failed requests (audit outcomes)"
  failures
  sts_session
  summary
}

main
