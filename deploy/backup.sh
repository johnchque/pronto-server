#!/bin/sh
# Back up Pronto's database: a compressed pg_dump, encrypted with `age`
# (https://age-encryption.org) before it's written, so the file can be copied
# anywhere (another server, cloud storage) without exposing your data.
#
#   deploy/backup.sh <backup-dir> <age-recipient>
#
# - <age-recipient>: an age public key (age1…). Keep the matching private key
#   OFF this server: it's needed to restore, and is what keeps the backups
#   private if the server is compromised.
# - Run from the folder with compose.yaml. Keeps the newest 14 backups.
# - Nightly, e.g. with cron (`crontab -e`):
#     15 3 * * * cd /opt/pronto && deploy/backup.sh /var/backups/pronto age1... >> /var/log/pronto-backup.log 2>&1
#
# Restore (on a fresh `docker compose up -d postgres`):
#   age -d -i key.txt pronto-….dump.age \
#     | docker compose exec -T postgres pg_restore -U pronto -d pronto --clean --if-exists --no-owner
set -eu

dir=${1:?usage: deploy/backup.sh <backup-dir> <age-recipient>}
recipient=${2:?usage: deploy/backup.sh <backup-dir> <age-recipient>}
command -v age >/dev/null || { echo "age is not installed (https://age-encryption.org)" >&2; exit 1; }

mkdir -p "$dir"
file="$dir/pronto-$(date -u +%Y-%m-%dT%H%M%SZ).dump.age"
tmp="$file.partial"
trap 'rm -f "$tmp"' EXIT

# -Fc: Postgres' compressed custom format (restore with pg_restore).
docker compose exec -T postgres pg_dump -U pronto -d pronto -Fc | age -r "$recipient" > "$tmp"
mv "$tmp" "$file"
echo "backup written: $file ($(wc -c < "$file" | tr -d " ") bytes)"

# Keep the newest 14.
ls -1t "$dir"/pronto-*.dump.age | tail -n +15 | while read -r old; do rm -f "$old"; done
