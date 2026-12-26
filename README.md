# Mriya

[![Ask DeepWiki](https://deepwiki.com/badge.svg)](
https://deepwiki.com/leynos/mriya)

**Teleport your builds to the cloud and back.**

Mriya is a command-line tool that offloads heavyweight builds and test suites
to short-lived cloud machines. It takes your working directory, syncs it to a
fresh remote VM, runs your command, streams the output back, and tears the
machine down—all without changing your local workflow.

The name is an homage to the Antonov An-225 *Mriya*, the world's largest cargo
aircraft. Just as that magnificent plane carried massive payloads across
continents, this tool carries your entire workspace to remote infrastructure
and brings the results home.

## Quick start

```bash
mriya run -- cargo test --workspace --all-features
```

That's it. Mriya provisions a VM, syncs your project (respecting `.gitignore`),
runs the command over SSH, and then attempts to tear the VM down and report any
failure to do so. When teardown succeeds, the exit code from your remote
command is preserved, so CI integration works out of the box. A teardown
failure makes the run fail and reports the teardown error instead of that exit
code.

## What it does

- **Git-aware sync** – Uses rsync with `.gitignore`-derived filters, so paths
  matching a per-directory `.gitignore` rule are normally excluded from the
  transfer. Rsync does not implement every Git ignore rule, so some paths Git
  would ignore can still travel; the
  [user guide](docs/users-guide.md#file-sync-semantics) lists the differences.
  An ignored path on the remote survives only when the receiving directory
  already holds the matching `.gitignore`, because rsync's default delete mode
  can remove it before that file arrives. Persistence *across* runs needs a
  cache volume: a later run never reuses the previous VM's own disk. The root
  volume is recorded as owned only when the create response reports it, and
  cleanup verifies its removal or retains the server while the root is
  unproven; see the
  [cleanup notes](docs/users-guide.md#cleanup-recovery-and-cancellation).
- **Live output streaming** – stdout and stderr stream back to your terminal in
  real time.
- **Exit code preservation** – If `cargo test` fails remotely with status 101,
  you get 101 locally, provided teardown succeeds; a teardown failure reports
  its own error instead.
- **Configurable instances and images** – Set a default instance type and image
  in configuration, or override either for one run with `--instance-type` and
  `--image`.
- **Cloud-init provisioning** – Pass cloud-config YAML or a first-boot script
  inline or from a file, and Mriya waits for it to finish before running your
  command.
- **Persistent cache volume** – Attach a Block Storage volume to each ephemeral
  VM and route Cargo, Go, Python, and Node caches onto it so builds stay
  incremental between runs. The attachment payload declares `volume_type` for
  an SBS cache entry, derived from the server's root volume, and cleanup
  detaches and preserves the cache before deleting the server. Volume creation
  through `mriya init` still posts to the Instances API's `b_ssd` endpoint,
  which Scaleway no longer supports. See
  [Use an existing volume](docs/users-guide.md#use-an-existing-volume) for the
  procedure and its limits, and
  [issue #153](https://github.com/leynos/mriya/issues/153) for the migration.
- **Ownership-aware cleanup and recovery** – Each run records every allocation
  in a durable journal and cleans up from that ledger on every exit, including
  cancellation: servers are powered off, preserved volumes detached, owned
  volumes and addresses deleted through the API that owns each one, and every
  absence verified by an identity-checked listing. A second `SIGINT` or
  `SIGTERM`, a crash, or an unverifiable cleanup leaves a journal that
  `mriya recover` replays. See
  [Cleanup, recovery, and cancellation](docs/users-guide.md#cleanup-recovery-and-cancellation)
  and the
  [cost and resource lifetime](docs/users-guide.md#cost-and-resource-lifetime)
  guidance.

## Current status

Mriya is an **MVP with a single backend: Scaleway**.

Implemented in code:

- Provisioning a Scaleway instance with a configurable type and image, from
  configuration defaults or per-run `--instance-type` / `--image` overrides.
- Inline and file-based cloud-init user-data, uploaded while the instance is
  stopped and before power-on, with Mriya waiting for cloud-init to finish
  before the remote command runs.
- Attaching, mounting, and routing language caches onto a configured Block
  Storage volume, with scripted coverage only. Attaching an `sbs_volume` is
  expected to fail until the migration in
  [issue #153](https://github.com/leynos/mriya/issues/153) adds the missing
  `volume_type` field, so today only volumes matching the current payload can
  be attached.
- Git-aware rsync sync, streamed output, exit-code preservation, and attempted
  teardown.

Implemented but **unverified against Scaleway, or known to be incomplete**:

- **Live provisioning is unverified in this revision.** The create request now
  omits `stopped` and `cloud_init`, and configured user-data is uploaded
  separately while the server is stopped
  ([issue #176](https://github.com/leynos/mriya/issues/176)). Responses for
  SBS-rooted servers previously failed to parse after the server exists
  ([issue #177](https://github.com/leynos/mriya/issues/177)); the current
  local model accepts the shape, but the reports are from 7 November 2026 and
  no live run of this revision has confirmed provisioning.
- **Teardown of a running server.** A reported raw `DELETE` was rejected with
  `precondition_failed` while the server was running. Cleanup now powers the
  guest off and confirms the `stopped` state before deleting, and its
  postconditions are asserted against a loopback provider API; no live run of
  this revision has confirmed it.
- **Cache volume creation is unsupported.**
  [Issue #153](https://github.com/leynos/mriya/issues/153) reports that
  `mriya init` fails because the Instances API no longer supports `b_ssd`
  volume creation. The attachment payload now declares `volume_type` for an SBS
  cache entry, and cleanup detaches and preserves the cache before deleting the
  server, but no live attachment of an externally created volume has been
  recorded. The [user guide](docs/users-guide.md#use-an-existing-volume) gives
  the details and the limits that apply to the existing-volume procedure.

Planned, not implemented:

- `mriya bake-image` for pre-baked images.
- Backends other than Scaleway — Hetzner Cloud, DigitalOcean, and AWS EC2.
- A native SSH client in place of the system `ssh` binary.
- Configurable lifecycle timeouts beyond the fixed readiness and cloud-init
  budgets.
- Structured progress reporting beyond the provisioning lines and the phase
  observations a benchmark can attach.

See the [roadmap](docs/roadmap.md) for the phased plan behind each item, and the
[user guide](docs/users-guide.md) for configuration and cost guidance.

### Cleanup: what is and is not verified

Cleanup works from the run's ownership ledger, not from a single handle, so a
failure after the create request normally leaves the server and any reported
root recorded for teardown. An unreadable create response recovers each
public-address entry independently, so one malformed entry cannot discard a
sibling identifier; an entry with no usable identifier or an unverified
allocation type keeps the server and leaves the allocation unresolved, with
every such entry persisted in the journal before any await so later reads or
rollback cannot erase it, because it may name an address whose release cannot
be tracked. The guard clears only after every recorded address is resolved, and
an address whose ownership remains unproven stays borrowed. An owned address is
released only when the provider reports it dynamic and the journal does not
record it static; a static report, or a journal entry recorded as static, is
retained as residual without a delete request. That protects journals written
by an earlier build that kept one of two contradictory create reports for the
same address and recorded it owned with no guard. A malformed address field or
a journal whose guard predates per-address entries leaves the number of
addresses unknown, so those guards clear only after the operator confirms
removal. The identifier of a root that no create response reported cannot
always be recovered; in that case cleanup keeps the server and the
unproven-root marker in the journal instead of deleting the server. It powers
that retained server off without deleting it and reports its identifier and
zone as residual. Once an operator verifies the root identifier or confirms
that the unproven root was removed,
`mriya recover --resolve-unproven-root TAG=VOLUME_ID|TAG=removed` records the
resolution and lets recovery delete the owned resources and settle the journal.
Likewise, after an operator verifies an owned dynamic address or confirms the
unaccounted addresses were removed,
`mriya recover --resolve-unaccounted-address TAG=IP_ID|TAG=removed` records the
resolution; repeat `TAG=IP_ID` once per recorded address, and the guard clears
only after the last one is resolved. Resolving one guard clears the shared
unknown-outcome flag only when no other guard remains. A volume create whose
request times out is treated as an ambiguous allocation rather than a refusal:
the pending marker stays in the journal and the volume is reconciled by tag, so
cleanup or a later recovery either finds and deletes it or keeps the journal. A
current recovery writes a migration barrier around a replayed version-1 journal
so an older build cannot rewrite or replay it beside the new claim; an
interrupted fallback publication is discovered and repaired by the next
recovery, obsolete backup and staging artefacts are retired out of discovery
before deletion, and the user guide documents the operator quiescence procedure
required during a mixed-version upgrade. Cleanup powers the guest off, detaches
preserved volumes, deletes owned servers, volumes, and addresses through the
API that owns each one, and confirms every absence with an identity-checked
listing. Its postconditions are asserted against a loopback provider API; the
opt-in live inventory suite compares provider listings before and after a run,
including around the cache lifecycle, but has no recorded executed result in
this repository, and it has no deliberate live readiness-failure injection.

Beyond those verified behaviours, two gaps remain:

- Live verification: the opt-in live inventory suite has no recorded executed
  result in this repository, and it has no deliberate live readiness-failure
  injection.
- [#153](https://github.com/leynos/mriya/issues/153) — migrate cache volume
  creation to the supported Block Storage API.

Read
[Cost and resource lifetime](docs/users-guide.md#cost-and-resource-lifetime)
before relying on a run estimate.

## Documentation

For configuration, credentials, and detailed usage:

- [User guide](docs/users-guide.md) – Credentials, sync behaviour, cache
  volume setup, cost and resource lifetime, and the backend's verified
  behaviour.
- [Migrating to 0.2.0](docs/migration-0.2.0.md) – Install the pinned build
  tools, put the prefix on `PATH`, and move configuration keys to the root-level
  `mriya.toml` shape.
- [Roadmap](docs/roadmap.md) – Phased development plan.
- [Backend RFCs](docs/rfcs/README.md) – Proposed Boat, Hetzner Cloud, and
  Ubicloud backends, with shared lifecycle and cost contracts.

## Requirements

- Rust 2024 edition (for building from source)
- A Scaleway account with API credentials
- `rsync` and `ssh` available on your PATH

## Licence

See [LICENSE](LICENSE) for details.
