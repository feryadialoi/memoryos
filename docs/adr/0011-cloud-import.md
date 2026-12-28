# ADR 0011: A memory moves to the cloud as rows, checked by the server

Status: accepted

The cloud becomes the one source of truth for people who move to it, so the import copies rows, not
statements. Committing the facts again would give them new ids, times and trust, lose the history and
the links between facts, and run every one through the review gate. `as_of` and `known_at` would then
answer differently.

`memoryos cloud import` reads the local database itself, not the local API, which hides history and
vectors. It sends the export format of the account page in chunks. The server accepts them only from a
review key of a person's own device, into that person's tenant. It treats rows as untrusted: unknown
tables and columns are refused, and every id a row points at must be visible in the tenant, because
PostgreSQL ignores row-level security when it checks foreign keys.

Each request stores all its rows or none, and a row that is there already stays. So an interrupted
import needs no state: the same command again fills in the rest. When both sides changed in between,
what was closed on either side stays closed, and the higher version of a block or page wins.

Something the account knows under the same name keeps the account's id, and the client renames it in the
rows that follow. The alternative, new ids for everything, would break ids people and agents saved.

Vectors are sent, not computed again. Both sides use one model, and the server refuses another. That
saves the VPS about a thousand embeddings per import.

There is no sync back. Two writable copies would need conflict rules for every kind of row.
