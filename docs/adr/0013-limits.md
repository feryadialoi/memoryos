# ADR 0013: Limits per person, and one size per memory

Status: accepted

Anyone may sign up, and the server is one small machine that runs its models itself. So a limit belongs
to a person, not to a key: a person can connect any number of computers, and each has its own keys.

A memory has one limit, its size. Limits on facts and pages alone would leave the source texts of facts
(up to 100,000 characters each), versions of pages and imported entities without one. The size is the
text plus a fixed cost per row, 4 KB for a row with a vector. It is an estimate of the disk used, made
from the rows themselves and measured before every write, so there is no counter that can drift from what
is stored. Requests running at the same time can each pass the check, so a memory can end a few requests
over its limit.

Requests per second do not protect the processor: one recall reads up to 20 texts with a model, and a
commit embeds up to 50. Each person therefore also has few of those running at once. The others of that
person wait, and other people's go in between.

At its limit a memory can still be read, searched, downloaded and cleaned up. Deleting the oldest facts
instead would lose what a person asked to keep.

The cap on new accounts per day bounds how fast the disk can fill: the cap times the size of a memory.
It is counted from the accounts that exist, so deleting an account gives its place back.

All limits are kept in the server process, like the limits per key.
