#!/bin/bash
# Aegis nightly Postgres backup.
# Keeps 7 days of compressed dumps in /root/backups/
# Wired into cron: 0 2 * * * /root/backup-db.sh >> /var/log/aegis-backup.log 2>&1

set -euo pipefail

BACKUP_DIR="/root/backups"
CONTAINER="aegis-self-hosted-postgres-1"
DB_USER="aegis"
DB_NAME="aegis"
RETENTION_DAYS=7
DATE=$(date +%Y-%m-%d_%H-%M-%S)
FILE="$BACKUP_DIR/aegis_${DATE}.sql.gz"

mkdir -p "$BACKUP_DIR"

echo "[$(date)] Starting backup..."

docker exec "$CONTAINER" pg_dump -U "$DB_USER" "$DB_NAME" | gzip > "$FILE"

SIZE=$(du -sh "$FILE" | cut -f1)
echo "[$(date)] Backup written: $FILE ($SIZE)"

# Prune old backups
find "$BACKUP_DIR" -name "aegis_*.sql.gz" -mtime +$RETENTION_DAYS -delete
KEPT=$(ls "$BACKUP_DIR"/aegis_*.sql.gz 2>/dev/null | wc -l)
echo "[$(date)] Pruned backups older than $RETENTION_DAYS days. Files kept: $KEPT"
