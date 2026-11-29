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
runs the command over SSH, and then runs ownership-aware cleanup. Cleanup
powers the server off, detaches the volumes it must keep, deletes the server
and the resources the run owns, and verifies each postcondition. When cleanup
succeeds, the exit code from your remote command is preserved, so CI
integration works out of the box. A cleanup failure makes the run fail and
reports the failure, with residual identifiers, instead of that exit code. Live
provisioning is currently blocked by the provider issues described under
[Current status](#current-status).

## What it does

- **Git-aware sync** – Uses rsync with `.gitignore`-derived filters, so paths
  matching a per-directory `.gitignore` rule are normally excluded from the
  transfer. Rsync does not implement every Git ignore rule, so some paths Git
  would ignore can still travel; the
  [user guide](docs/users-guide.md#file-sync-semantics) lists the differences.
  An ignored path on the remote survives only when the receiving directory
  already holds the matching `.gitignore`, because rsync's default delete mode
  can remove it before that file arrives. Persistence *across* runs needs a
  cache volume: a later run never reuses the previous VM's own disk. Cleanup
  removes the server's owned boot volume and verifies the result; see the
  [cleanup notes](docs/users-guide.md#cleanup-what-is-and-is-not-verified).
- **Live output streaming** – stdout and stderr stream back to your terminal in
  real time.
- **Exit code preservation** – If `cargo test` fails remotely with status 101,
  you get 101 locally, provided cleanup succeeds; a cleanup failure reports its
  own error instead.
- **Configurable instances and images** – Set a default instance type and image
  in configuration, or override either for one run with `--instance-type` and
  `--image`.
- **Cloud-init provisioning** – Pass cloud-config YAML or a first-boot script
  inline or from a file, and Mriya waits for it to finish before running your
  command.
- **Persistent cache volume** – Attach a Block Storage volume to each ephemeral
  VM and route Cargo, Go, Python, and Node caches onto it so builds stay
  incremental between runs. Volume creation through `mriya init` still fails
  because the Instances API no longer creates `b_ssd` volumes
  ([issue #153](https://github.com/leynos/mriya/issues/153)). Attachment now
  names `volume_type: sbs_volume` for Block Storage, but live verification is
  blocked by the provisioning issues below. See
  [Use an existing volume](docs/users-guide.md#use-an-existing-volume) for the
  procedure and its limits.
- **Verified cleanup** – Every run records what it allocates in an ownership
  ledger and a durable recovery journal, then powers the server off, detaches
  the volumes it keeps, deletes the server and the resources it owns, and
  confirms each is gone. A run that fails during provisioning, is interrupted,
  or fails during cleanup still reaches ownership-aware cleanup, and
  `mriya recover` replays any journal left behind. See
  [Cleanup: what is and is not verified](docs/users-guide.md#cleanup-what-is-and-is-not-verified)
  and the
  [cost and resource lifetime](docs/users-guide.md#cost-and-resource-lifetime)
  guidance.

## Current status

Mriya is an **MVP with a single backend: Scaleway**.

Implemented in code:

- Provisioning a Scaleway instance with a configurable type and image, from
  configuration defaults or per-run `--instance-type` / `--image` overrides.
- Inline and file-based cloud-init user-data, with Mriya waiting for cloud-init
  to finish before the remote command runs.
- Attaching, mounting, and routing language caches onto a configured Block
  Storage volume, with scripted coverage only. The attachment request now names
  `volume_type: sbs_volume`; volume creation through `mriya init` remains
  unsupported until the migration in
  [issue #153](https://github.com/leynos/mriya/issues/153).
- Git-aware rsync sync, streamed output, and exit-code preservation.
- Ownership-aware cleanup from a durable ledger, including partial
  provisioning, SIGINT/SIGTERM cancellation, residual-identifier reporting, and
  `mriya recover`.

Implemented but **not currently functional against Scaleway**:

- **Live provisioning is blocked at server creation.** The create request still
  sends `stopped` and, when configured, `cloud_init`;
  [issue #176](https://github.com/leynos/mriya/issues/176) reports the
  Instances API rejecting both fields, so every `mriya run` and `mriya init`
  that reaches creation fails. Responses for SBS-rooted servers also fail to
  parse after the server exists
  ([issue #177](https://github.com/leynos/mriya/issues/177)). Both reports are
  from 7 November 2026 against an earlier revision, not from a live run of this
  revision.
- **Live cleanup remains unverified.** The code now powers the server off
  before deleting it, detaches retained and borrowed volumes, and deletes only
  resources recorded as owned. No current live run reaches that path because
  creation is blocked, and the reported probe that found the raw `DELETE`
  rejected ([issue #154](https://github.com/leynos/mriya/issues/154)) used
  scratch patches for #176 and #177. The loopback fake exercises the production
  cleanup sequence, but it is not a live provider result.
- **Cache creation remains unsupported.** `mriya init` still calls the
  Instances API `b_ssd` creation endpoint, which Scaleway no longer supports
  ([issue #153](https://github.com/leynos/mriya/issues/153)). The attachment
  request now names `volume_type: sbs_volume`, so the previously missing field
  is no longer the blocker; no live success has been recorded. The
  [user guide](docs/users-guide.md#use-an-existing-volume) gives the details
  and the limits that apply to the existing-volume procedure.

Planned, not implemented:

- `mriya bake-image` for pre-baked images.
- Backends other than Scaleway — Hetzner Cloud, DigitalOcean, and AWS EC2.
- A native SSH client in place of the system `ssh` binary.
- Configurable lifecycle timeouts.
- Structured progress reporting.

See the [roadmap](docs/roadmap.md) for the phased plan behind each item, and the
[user guide](docs/users-guide.md) for configuration and cost guidance.

### Cleanup: what is and is not verified

Cleanup works from an ownership ledger rather than a single server handle.
Every allocation the provider reports is recorded as soon as it is confirmed,
and the ledger is persisted to a recovery journal before the first create
request. Cleanup also recovers an unrecorded boot volume from the server's own
volume map, so a crash between recording the server and its root cannot leave
the root behind. On success, remote failure, readiness or sync failure,
cancellation, and partial provisioning, cleanup:

1. powers the server off and waits until the provider reports `stopped`;
2. detaches retained and borrowed volumes and verifies the detachment;
3. deletes the server and confirms absence through a successful,
   identity-checked listing;
4. deletes owned volumes and public IPs through the API that owns each, and
   confirms they are gone.

A 404 is treated as evidence, not proof: absence requires a successful listing
that returns no matching identifier. A 401 or 403 is a failure, reported with
residual identifiers. Running cleanup again after it succeeded is safe.
Retained and borrowed volumes are never deleted, and `mriya recover` replays
journals left by a crash or a second signal.

Two limits remain. First, no current live run reaches cleanup: creation is
blocked by issues 176 and 177, so the loopback fake is the only executed
evidence for the sequence, and the earlier live probe used scratch patches for
those issues. Second, `mriya init` still cannot create a volume against the
Instances API (#153), although the failure now deletes a volume it created
before formatting and names a formatted volume that remains recoverable by ID.

Two open issues track the remaining gaps:

- [#153](https://github.com/leynos/mriya/issues/153) — migrate cache volumes to
  the supported Block Storage API.
- [#155](https://github.com/leynos/mriya/issues/155) — make boot-volume type and
  size explicit.

Read
[Cost and resource lifetime](docs/users-guide.md#cost-and-resource-lifetime)
before relying on a run estimate.

## Documentation

For configuration, credentials, and detailed usage:

- [User guide](docs/users-guide.md) – Credentials, sync behaviour, cache
  volume setup, cost and resource lifetime, and the backend's verified
  behaviour.
- [Migrating to 0.2.0](docs/migration-0.2.0.md) – Install the pinned build
  tools and put the prefix on `PATH`.
- [Roadmap](docs/roadmap.md) – Phased development plan.

## Requirements

- Rust 2024 edition (for building from source)
- A Scaleway account with API credentials
- `rsync` and `ssh` available on your PATH

## Licence

See [LICENSE](LICENSE) for details.
