#!/bin/sh
# Backs up the database of deploy/docker-compose.yml, and proves that a backup restores.
#
#   deploy/backup.sh          write a dump and delete all but the newest 14
#   deploy/backup.sh check    restore the newest dump into a throwaway container and compare it
#
# Dumps hold everybody's memory: they are readable by this user only. MEMORYOS_BACKUP_DIR is where
# they go, ~/backups/memoryos by default.
set -eu
umask 077

deploy=$(cd "$(dirname "$0")" && pwd)
folder=${MEMORYOS_BACKUP_DIR:-$HOME/backups/memoryos}
keep=14

compose() {
  docker compose -f "$deploy/docker-compose.yml" "$@"
}

# Rows per table. A superuser reads every tenant.
rows='SELECT string_agg(format($$%s=%s$$, relname, (xpath($$/row/c/text()$$,
  query_to_xml(format($$SELECT count(*) AS c FROM %I$$, relname), false, true, $$$$)))[1]),
  chr(10) ORDER BY relname) FROM pg_class
  WHERE relkind = $$r$$ AND relnamespace = $$public$$::regnamespace'

newest() {
  find "$folder" -name 'memoryos-*.dump' | sort | tail -n 1
}

backup() {
  mkdir -p "$folder"
  name="$folder/memoryos-$(date -u +%Y%m%dT%H%M%SZ)"
  trap 'rm -f "$name.part"' EXIT
  compose exec -T postgres pg_dump -U memoryos -d memoryos -Fc > "$name.part"
  # A dump cut short has no readable table of contents.
  compose exec -T postgres pg_restore --list < "$name.part" > /dev/null
  mv "$name.part" "$name.dump"
  find "$folder" -name 'memoryos-*.dump' | sort -r | tail -n +$((keep + 1)) | while read -r old; do
    rm -f "$old"
  done
  echo "wrote $name.dump ($(du -h "$name.dump" | cut -f1))"
}

check() {
  dump=$(newest)
  [ -n "$dump" ] || { echo "no dump in $folder" >&2; exit 1; }
  scratch="memoryos-backup-check-$$"
  trap 'docker rm -f -v "$scratch" > /dev/null 2>&1' EXIT
  docker run -d --name "$scratch" --network none -e POSTGRES_USER=memoryos -e POSTGRES_DB=memoryos \
    -e POSTGRES_HOST_AUTH_METHOD=trust pgvector/pgvector:pg17 > /dev/null
  # The image starts Postgres twice: only the second start listens on TCP.
  tries=0
  until docker exec "$scratch" pg_isready -q -h 127.0.0.1 -U memoryos -d memoryos; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || { echo "the throwaway database did not start" >&2; exit 1; }
    sleep 1
  done
  # A dump does not carry roles, and grants to this one.
  docker exec "$scratch" psql -q -U memoryos -d memoryos -c 'CREATE ROLE memoryos_app NOLOGIN'
  docker exec -i "$scratch" pg_restore -U memoryos -d memoryos --exit-on-error < "$dump"
  echo "$dump restores. Rows in it:"
  docker exec "$scratch" psql -U memoryos -d memoryos -Atc "$rows"
}

case "${1:-backup}" in
  backup) backup ;;
  check) check ;;
  *) echo "usage: $0 [backup|check]" >&2; exit 2 ;;
esac
