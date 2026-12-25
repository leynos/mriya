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
- **Persistent cache volume** – Attach a Block Storage volume to each ephemeral
  VM and route Cargo, Go, Python, and Node caches onto it so builds stay
  incremental between runs. Neither half works against Scaleway today: volume
  creation through `mriya init` fails, and attaching an `sbs_volume` is
  expected to be rejected because the request omits `volume_type`. See
  [Use an existing volume](docs/users-guide.md#use-an-existing-volume) for the
  procedure and its limits, and
  [issue #153](https://github.com/leynos/mriya/issues/153) for the migration.
- **Attempted teardown with reported failures** – Whenever provisioning has
  returned a server handle, Mriya asks the provider to delete that server after
  the run, successful or not, and surfaces a teardown failure instead of
  discarding it. Two cases escape that: a provisioning failure that never
  yields a handle, and an interrupted run, because Mriya handles neither
  `SIGINT` nor `SIGTERM` and Ctrl+C therefore exits without sending the delete.
  Both can leave a server behind. What this establishes is narrower than
  "guaranteed cleanup"; see
  [Cleanup: what is and is not verified](docs/users-guide.md#cleanup-what-is-and-is-not-verified)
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
- **A running server could not be deleted in the reported probe.**
  [Issue #154](https://github.com/leynos/mriya/issues/154) reports that the raw
  `DELETE /servers/{id}` Mriya sends was rejected with `precondition_failed`
  while the server was running, leaving it up. That probe used scratch patches
  for #176 and #177 to reach teardown; the #176 behaviour is now in the code,
  but teardown of a running server remains unverified while #154 is open.
- **Cache attachment and creation are unsupported.**
  [Issue #153](https://github.com/leynos/mriya/issues/153) reports that a live
  attachment of an SBS volume was rejected because the payload omits
  `volume_type`, and that `mriya init` fails because the Instances API no
  longer supports `b_ssd` volume creation. No volume type has verified support
  today, and Mriya does not detach the cache before teardown; Scaleway's
  [Block Storage FAQ](https://www.scaleway.com/en/docs/block-storage/faq/)
  warns that an API deletion can delete attached volumes and advises detaching
  first. Whether Mriya's deletion removes a cache volume is unverified. The
  [user guide](docs/users-guide.md#use-an-existing-volume) gives the details
  and the limits that apply to the existing-volume procedure.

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
[Block Storage FAQ](https://www.scaleway.com/en/docs/block-storage/faq/), so
cache survival through teardown is unverified.

Mriya does not inventory every resource a run can create, and it cannot destroy
a server when provisioning fails after the create request succeeded but before
a handle was returned — for example, while attaching a volume or powering the
instance on. Root storage is chosen by the provider rather than by Mriya, so
its type and size are implicit. The live reports above used scratch patches for
issues 176 and 177 so that the later paths could be reached.

Three open issues track the gap:

- [#153](https://github.com/leynos/mriya/issues/153) — migrate cache volumes to
  the supported Block Storage API.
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
