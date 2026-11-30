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
  volume itself can outlive the server and stay billable; see the
  [cleanup notes](docs/users-guide.md#cleanup-what-is-and-is-not-verified).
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
- **Persistent cache volume** – Create a Block Storage volume with `mriya init`
  and attach it to each ephemeral VM with `volume_type: sbs_volume`, routing
  Cargo, Go, Python, and Node caches onto it so builds stay incremental between
  runs. Mriya resolves the guest disk by the volume's `volume-<uuid>` serial
  and routes caches only after the mount is verified; teardown detaches the
  volume before deleting the server. Legacy `b_ssd` volumes are refused. See
  [Persistent cache volume](docs/users-guide.md#persistent-cache-volume) and
  [Migrating a legacy cache volume](docs/cache-volume-migration.md).
- **Attempted teardown with reported failures** – Whenever provisioning has
  returned a server handle, Mriya asks the provider to delete that server after
  the run, successful or not, and surfaces a teardown failure instead of
  discarding it. A configured cache volume is unmounted and detached first,
  because Scaleway deletes attached volumes with the server; if detachment
  fails, the VM is retained and both IDs are reported. Two cases escape that: a
  provisioning failure that never yields a handle, and an interrupted run,
  because Mriya handles neither `SIGINT` nor `SIGTERM` and Ctrl+C therefore
  exits without sending the delete. Both can leave a server behind. What this
  establishes is narrower than "guaranteed cleanup"; see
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
- Creating a Block Storage volume through the Block Storage API, attaching and
  detaching it with `volume_type: sbs_volume`, resolving the guest device by its
  `volume-<uuid>` serial, and routing language caches only after the mount is
  verified. Every request path has loopback coverage, and the mount and format
  scripts have a fake-tool suite; no live run of this revision has been
  recorded.
- Git-aware rsync sync, streamed output, exit-code preservation, and attempted
  teardown.

Implemented but **not currently functional against Scaleway**:

- **Live provisioning is blocked at server creation.** The create request still
  sends `stopped` and, when configured, `cloud_init`;
  [issue #176](https://github.com/leynos/mriya/issues/176) reports the
  Instances API rejecting both fields, so every `mriya run` and `mriya init`
  that reaches creation fails. An earlier revision's responses for SBS-rooted
  servers also failed to parse
  ([issue #177](https://github.com/leynos/mriya/issues/177)); the current
  local response model accepts that shape but has not been verified live. Both
  reports are from 7 November 2026 against an earlier revision, not from a live
  run of this revision.
- **A running server could not be deleted in the reported probe.**
  [Issue #154](https://github.com/leynos/mriya/issues/154) reports that the raw
  `DELETE /servers/{id}` Mriya sends was rejected with `precondition_failed`
  while the server was running, leaving it up. That probe used scratch patches
  for #176 and #177 to reach teardown, and the unmodified revision fails
  earlier, so the current revision's own teardown result is unverified.

Planned, not implemented:

- `mriya bake-image` for pre-baked images.
- Backends other than Scaleway — Hetzner Cloud, DigitalOcean, and AWS EC2.
- A native SSH client in place of the system `ssh` binary.
- Configurable lifecycle timeouts and signal handling.
- Structured progress reporting.

See the [roadmap](docs/roadmap.md) for the phased plan behind each item, and the
[user guide](docs/users-guide.md) for configuration and cost guidance.

### Cleanup: what is and is not verified

Mriya sends a delete request for the server and polls until the provider stops
listing it; the integration test asserts only that disappearance. Two provider
behaviours narrow that further: in the reported probe, the raw `DELETE` was
rejected while the server was running
([issue #154](https://github.com/leynos/mriya/issues/154)); and an API
deletion can delete attached volumes, according to Scaleway's
[Block Storage FAQ](https://www.scaleway.com/en/docs/block-storage/faq/). Mriya
therefore unmounts and detaches a configured cache, waits for the volume to
report `available`, and only then deletes the server. The scripted tests assert
that order and the recovery message; no live run of this revision has observed
the cache surviving a teardown.

Mriya does not inventory every resource a run can create. A failure after the
create request succeeds attempts to delete the server before returning the
error, including a root-volume verification failure. It deliberately keeps the
server, and names it in the error, when the cache volume may still be attached:
an ambiguous attachment failure or a failed detach. A response whose server
identifier cannot be recovered can still leave one behind. Root storage is not
implicit: Mriya resolves a boot-volume plan from the zone catalogue and the
image, sends it as `volumes["0"]`, and reads the created root back. The live
reports above used scratch patches for issues 176 and 177 so that the later
paths could be reached.

Two open issues track the gap:

- [#154](https://github.com/leynos/mriya/issues/154) — verify complete teardown
  and recover partial provisioning.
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
