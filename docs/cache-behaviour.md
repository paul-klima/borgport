# borg cache behaviour & the `cache` setting

borg keeps a per-repository cache (chunks index + files cache). When a repo is
written by one client and then accessed by another whose cache predates that
change, borg must **resync the chunks cache** — expensive on large repos.

borgport supports `cache = "host" | "stick" | "tmpfs"` (global, per-project
overridable). The recommendation below is backed by an experiment against real
borg 1.4.

## Experiment

One repo, backed up repeatedly, counting "Synchronizing chunks cache" events.

**Per-host cache, hosts alternating** (each host has its own `BORG_BASE_DIR`):

| step | who | resync |
|------|-----|--------|
| A1 | host A (first use) | 1 (initial build) |
| B1 | host B (first use) | 1 (initial build) |
| A2 | host A again | **1** (B1 changed the repo) |
| B2 | host B again | **1** (A2 changed the repo) |

Every host switch pays a resync.

**Shared cache, serial access** (one `BORG_BASE_DIR`, as with `cache="stick"`):

| step | resync |
|------|--------|
| S1 | 1 (initial build) |
| S2 | **0** |
| S3 | **0** |

After the first build there is no resync.

## Why

The multi-client resync penalty comes from each host keeping its *own* cache.
Because the borgport stick is physically attached to only one host at a time,
access is **serial**: a shared cache on the stick is left in sync by whichever
host wrote last, so the next host finds it already current.

Correctness never depends on the cache — dedup always considers all chunks in
the repo. The cache is purely a performance optimisation.

## Recommendation

- **`cache = "stick"` (default)** — best for the shared-repo, multi-host,
  serial-access model: avoids repeated resyncs, portable, host stays clean.
  Cost: cache lives on (slower) USB storage.
- **`cache = "host"`** — fastest local IO, but resyncs on every host switch;
  reasonable if a repo is almost always used from one host.
- **`cache = "tmpfs"`** — RAM, host stays clean, rebuilt each session; fine for
  small repos.

The security dir (rollback protection) is always kept on the stick, separate
from the cache.
