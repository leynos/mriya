# Mriya user guide

Mriya provisions a short‑lived Scaleway virtual machine (VM), syncs the working
tree, runs a command over secure shell (SSH), and tears the VM down. This guide
explains how to configure credentials and what guarantees the minimum viable
product (MVP) backend provides.

## Configure credentials (ortho-config)

The command-line interface (CLI) uses `ortho-config` layering: defaults <
config files < environment < CLI flags. Environment variables use the `SCW_`
prefix:

- `SCW_SECRET_KEY` (required) — Scaleway application programming interface
  (API) secret key.
- `SCW_ACCESS_KEY` (optional) — recorded for future audit features.
- `SCW_DEFAULT_PROJECT_ID` (required) — project to bill instances to.
- `SCW_DEFAULT_ORGANIZATION_ID` (optional) — only needed for org-scoped calls.
- `SCW_DEFAULT_ZONE` — defaults to `fr-par-1`.
- `SCW_DEFAULT_INSTANCE_TYPE` — defaults to `DEV1-S`. The default is a
  starting point, not a cost guarantee; see
  [Cost and resource lifetime](#cost-and-resource-lifetime).
- `SCW_DEFAULT_IMAGE` — defaults to `Ubuntu 24.04 Noble Numbat`.
- `SCW_DEFAULT_ARCHITECTURE` — defaults to `x86_64`.
- `SCW_CLOUD_INIT_USER_DATA` — optional cloud-init user-data content.
- `SCW_CLOUD_INIT_USER_DATA_FILE` — optional path to a cloud-init user-data
  file.

For configuration files, place `mriya.toml` under the usual XDG (X Desktop
Group) config locations. Values are merged with the same precedence; CLI flags
override everything. Set `MRIYA_CONFIG_PATH` to point to a specific config file
to override discovery.

Example `mriya.toml`:

<!-- tested-example: config-example -->
```toml
[scaleway]
secret_key = "scw-secret-key-here"
default_project_id = "11111111-2222-3333-4444-555555555555"

[sync]
ssh_identity_file = "~/.ssh/id_ed25519"
ssh_user = "ubuntu"
```

## Configuration validation

Mriya validates all required fields at startup. If a required field is missing,
the error message includes guidance on how to provide the value:

<!-- tested-example: missing-field-message -->
```text
missing Scaleway API secret key: set SCW_SECRET_KEY or add secret_key to [scaleway] in mriya.toml
```

Required fields for Scaleway credentials: `secret_key`, `default_project_id`,
`default_image`, `default_instance_type`, `default_zone`,
`default_architecture`.

Required sync settings: `ssh_identity_file`.

## File sync semantics

Mriya syncs the working tree with
`rsync -az --delete --filter=":- .gitignore"`, so `.gitignore` patterns act as
transfer filters. The filter is not a full implementation of Git's ignore
rules, and five differences matter:

- It reads per-directory `.gitignore` files only, so `.git/info/exclude` and
  `core.excludesFile` have no effect and a path ignored only through them still
  transfers.
- It does not apply Git's `!` re-inclusion, so a file re-included after an
  ignore rule is still excluded by the transfer and can be missing from the
  remote workspace.
- It does not match the zero-directory case of a `**/` pattern. A rule such as
  `config/**/secrets.env` ignores `config/secrets.env` in Git, but rsync does
  not match it there, so the file can transfer.
- It treats a backslash as an escape only when the pattern also contains a
  wildcard. Git reads `\#secret` as the literal name `#secret` and ignores that
  file, while rsync compares `\#secret` literally, finds no match, and
  transfers the file.
- Its patterns are applied as transfer filters rather than as an ignore index,
  so an untracked but unignored file still travels.

An ignored path already present on the remote survives only when the receiving
directory already holds the matching `.gitignore`. Rsync deletes during the
transfer by default, before the per-directory filter file is updated, so a
fresh remote that has no `.gitignore` yet can lose a pre-existing `target/`
before the filter that protects it arrives. Once both sides hold the same
`.gitignore`, ignored cache paths are preserved within that VM. Persisting
build outputs *across* runs also needs the cache volume, because each run uses
a fresh VM. The `.git` directory is excluded from transfer.

Remote commands execute through the system `ssh` client, and Mriya mirrors the
remote exit code when cleanup succeeds. If `cargo test` fails remotely with
exit status 101, the local process will also exit 101. If cleanup then fails,
the run exits 1 and the diagnostic keeps the remote status alongside the
cleanup failure and any residual identifiers. Commands run via `sync_and_run`
automatically `cd` into `MRIYA_SYNC_REMOTE_PATH` before execution, so callers
do not need to prefix their commands with a directory change.

## Run a command remotely

Use `mriya run -- <command>` to provision a VM, sync the working tree, and run
the provided command over SSH. Output streams live to the local terminal using
the system `ssh` client and the configured `rsync` binary. When cleanup
succeeds, the CLI exits with the remote command's status code; a cleanup
failure exits with the cleanup error instead and reports residual identifiers.
Two less common cases are different. When a remote command is killed by a
signal, the status depends on how the remote shell ran it: with the default
cache-routing preamble the shell forks and reports 128 plus the signal number
(143 for `SIGTERM`, 139 for `SIGSEGV`), and Mriya returns that unchanged; when
the shell instead replaces itself with the command, OpenSSH reports 255, and
Mriya returns 255. If the local `ssh` process itself ends without an exit
status for any other reason, Mriya exits with code 1 and reports the missing
status. SIGINT and SIGTERM delivered to Mriya are handled locally; see
[Signals and exit codes](#signals-and-exit-codes).

To override the Scaleway instance type or image for a single run, pass
`--instance-type` and/or `--image`:

<!-- tested-example: instance-overrides -->
```bash
mriya run --instance-type DEV1-M --image "Ubuntu 24.04 Noble Numbat" -- cargo test
```

The Scaleway backend validates that the instance type exists in the selected
zone from the provider's response to the create-server request; there is no
preflight availability check before the request is sent. Image labels are
resolved for the selected architecture and zone:

1. Mriya queries project-scoped images with the requested label and
   architecture as provider-side filters. Any result from that query is used.
2. Only when that query returns nothing — whether the project has no images at
   all or none match the label and architecture — does Mriya query public
   images the same way. The two result sets are never merged.
3. Candidates are filtered to images the provider reports as `available`, and
   the newest by creation date is chosen. If none remain, resolution fails with
   an image-not-found error.

Unsupported values yield provider-specific errors (for example, unknown
instance types).

## Cloud-init provisioning

Mriya can pass a cloud-init *user-data* payload through to the provider when
creating the VM. This allows installation of system packages or other
first-boot provisioning before the remote command starts.

Provide user-data either inline or via a local file:

<!-- tested-example: cloud-init-file -->
```bash
mriya run --cloud-init-file ./cloud-init.yml -- jq --version
```

Or inline (handy for short scripts):

<!-- tested-example: cloud-init-inline -->
```bash
mriya run --cloud-init "#!/bin/sh\necho ready" -- sh -lc 'echo ok'
```

A file path starting with `~/` is expanded through `HOME` before the file is
read:

<!-- tested-example: cloud-init-tilde-path -->
```bash
mriya run --cloud-init-file '~/cloud-init.yml' -- jq --version
```

Quote the path. Unquoted, your shell expands `~` itself before Mriya sees it,
so the path arrives already absolute; quoting hands Mriya the tilde and lets
the rule below apply.

If `HOME` is absent the path is passed through unchanged, which is what a shell
does for a path it cannot expand. If `HOME` is set but is not valid UTF-8, the
run fails with an error naming the file and suggesting an absolute path, rather
than silently reading a path built from replacement characters that may name a
different file. The same rule applies to a `~/.ssh/...` identity path: the
error names the configured `ssh_identity_file` and says to use an absolute one.
`mriya init` reaches the same expansion when it runs its format command over
SSH, and reports the same cause rather than a bare volume-format failure.

When cloud-init user-data is configured, Mriya:

- syncs the workspace as usual
- waits for cloud-init to finish (by checking
  `/var/lib/cloud/instance/boot-finished`)
- only then executes the remote command

Cloud-init settings use `ortho-config` layering with the `SCW_` prefix:

- `SCW_CLOUD_INIT_USER_DATA` — cloud-init user-data content (optional).
- `SCW_CLOUD_INIT_USER_DATA_FILE` — path to a file containing cloud-init
  user-data (optional).

In `mriya.toml`, configure one of the following under `[scaleway]`:

- `cloud_init_user_data = "..."` (inline)
- `cloud_init_user_data_file = "./cloud-init.yml"` (file-based)

Commands always execute from `MRIYA_SYNC_REMOTE_PATH` (default:
`/home/ubuntu/project`) so `mriya run -- cargo test` mirrors running
`cargo test` locally after syncing the workspace. Customize the remote user,
working directory, or SSH flags via the `MRIYA_SYNC_` variables described below.

> Security: host key checking defaults to disabled
> (`MRIYA_SYNC_SSH_STRICT_HOST_KEY_CHECKING=false`)
> with `MRIYA_SYNC_SSH_KNOWN_HOSTS_FILE=/dev/null` to keep ephemeral VM setup
> friction low. This sacrifices MITM protection and is suitable only for
> trusted, short-lived environments. Enable strict checking and a real known
> hosts file when connecting to persistent or untrusted hosts.

Sync settings use `ortho-config` layering with the `MRIYA_SYNC_` prefix:

- `MRIYA_SYNC_SSH_IDENTITY_FILE` (required) — path to the SSH private key file
  for remote authentication. Supports tilde expansion (e.g.,
  `~/.ssh/id_ed25519`).
- `MRIYA_SYNC_RSYNC_BIN` — path to the `rsync` executable (default: `rsync`).
- `MRIYA_SYNC_SSH_BIN` — path to the `ssh` executable (default: `ssh`).
- `MRIYA_SYNC_SSH_USER` — remote user for rsync and SSH (default: `root`).
- `MRIYA_SYNC_REMOTE_PATH` — remote working directory
  (default: `/home/ubuntu/project`).
- `MRIYA_SYNC_SSH_BATCH_MODE` — set to `false` to allow interactive SSH
  prompts (default: `true`).
- `MRIYA_SYNC_SSH_STRICT_HOST_KEY_CHECKING` — set to `true` to enforce host key
  verification (default: `false`).
- `MRIYA_SYNC_SSH_KNOWN_HOSTS_FILE` — path to a known hosts file (default:
  `/dev/null` when host key checking is disabled).
- `MRIYA_SYNC_VOLUME_MOUNT_PATH` — mount path for the persistent cache volume
  (default: `/mriya`).
- `MRIYA_SYNC_ROUTE_BUILD_CACHES` — set to `false` to disable automatic cache
  routing to the mounted volume (default: `true`).
- `MRIYA_SYNC_CREATE_CACHE_DIRECTORIES` — set to `false` to disable automatic
  creation of cache subdirectories on the mounted volume (default: `true`).

## Persistent cache volume

Mriya can attach a Block Storage volume to the ephemeral VM for caching build
artefacts between runs. When configured, Mriya attaches the volume to the newly
created, stopped server and then powers it on; after boot it attempts to mount
the volume at `/mriya`. Place build caches (such as Cargo's target directory)
on this volume to persist compiled dependencies across runs.

> Important: `mriya init` is expected to fail against Scaleway today. It calls
> the Instances API volume endpoint with the `b_ssd` type, and Scaleway's
> [changelog](https://www.scaleway.com/en/docs/changelog/) states that creating
> new block volumes through the Instances API has been impossible since
> 30 April 2025. There is no recorded live success for `mriya init`. The
> migration is tracked in
> [issue #153](https://github.com/leynos/mriya/issues/153).

### Use an existing volume

> Important: no live run of this revision can currently reach the cache path.
> Server creation itself is rejected because the create request still sends
> `stopped` and `cloud_init`
> ([issue #176](https://github.com/leynos/mriya/issues/176)), and responses for
> SBS-rooted servers fail to parse
> ([issue #177](https://github.com/leynos/mriya/issues/177)).
> The attachment request now names `volume_type: sbs_volume` for a Block Storage
> cache, so the field missing from the earlier live probe is present, but no
> live run has verified attachment. If the provider rejects the attachment
> after the server exists, ownership-aware cleanup deletes the stopped server
> through the ledger. Read
> [Cleanup: what is and is not verified](#cleanup-what-is-and-is-not-verified)
> before relying on the procedure.

An existing, formatted volume can be configured without running `mriya init`.
The steps are:

1. Start from a Block Storage volume in the same availability zone as the
   instances. Mriya sends `volume_type: sbs_volume` for a Block Storage cache;
   a local volume is attached by identifier alone. If the volume has no
   filesystem yet, attach it to a temporary instance and run
   `sudo mkfs.ext4 -F <device>` there, naming the device; Scaleway's
   [mount-a-volume guide](https://www.scaleway.com/en/docs/block-storage/how-to/mount-a-volume/)
   covers identifying it. Formatting erases the volume, so confirm the device
   name before running the command. `mriya init` would run the same
   `mkfs.ext4 -F` invocation, but its creation step does not currently succeed.
   Detach the volume from any other server before recording its ID, because
   Mriya treats a volume as attachable by only one instance at a time (see
   [Concurrency](#concurrency)). Then delete the temporary instance, and check
   that its boot volume and any public IP it held are gone too; a leftover
   instance, volume, or address stays billable. A temporary instance you create
   by hand is yours to clean up. Mriya does not check the filesystem or the
   attachment state: an unformatted volume fails to mount silently (the mount
   discards its error), and cache routing is then skipped, so builds write to
   the root disk instead.
2. Record its ID in configuration, either by exporting
   `SCW_DEFAULT_VOLUME_ID` with the volume's UUID as its value:

   <!-- tested-example: cache-volume-env -->
   ```bash
   export SCW_DEFAULT_VOLUME_ID="11111111-2222-3333-4444-555555555555"
   ```

   or by setting `default_volume_id` under `[scaleway]` in `mriya.toml`:

   <!-- tested-example: cache-volume-setting -->
   ```toml
   [scaleway]
   default_volume_id = "11111111-2222-3333-4444-555555555555"
   ```

3. Run the build command on the remote host:

   <!-- tested-example: run-with-cache -->
   ```bash
   mriya run -- cargo build
   ```

The scripted request tests assert that a Block Storage attachment names
`volume_type: sbs_volume`. The rejection itself was observed live on
7 November 2026: attaching a 20 GiB SBS volume failed with
`{"type": "not_found", "resource": "instance_volume", ...}` because the payload
did not declare `volume_type: sbs_volume`
([issue #153](https://github.com/leynos/mriya/issues/153)). The field has
since been added, but no live run has confirmed attachment because server
creation is blocked.

### Create and format a volume with `mriya init`

`mriya init` is intended to create and format a volume in the configured zone
and write the new volume ID into `mriya.toml`, but its creation call does not
currently succeed against Scaleway, as described above. When creation does
succeed, the new volume is owned by the run until `mkfs.ext4` succeeds:

- A failure before formatting deletes the volume and names its identifier in
  the error. The formatter instance is cleaned up through the ownership ledger,
  and a failed create is reconciled by allocation tag before it is reported.
- After formatting succeeds the volume is promoted to retained, so cleanup
  detaches it and never deletes it. If the configuration write then fails, the
  error names the volume ID and zone and prints the exact setting to add:

  <!-- tested-example: init-retained-setting -->
  ```text
  [scaleway]
  default_volume_id = "<volume-id>"
  ```

  together with `SCW_DEFAULT_VOLUME_ID=<volume-id>` and the `mriya recover`
  step that confirms it. A formatted volume is recoverable by ID rather than
  being silently lost or destroyed.

`mriya init --force` replaces an existing configured volume ID. The previously
configured volume is not deleted, so both are billed until the old one is
removed by hand.

> Important: because volume creation itself fails today, the ownership path
> above has scripted coverage only. If a creation request's outcome cannot be
> reconciled, the command reports an unknown allocation outcome and keeps the
> journal for `mriya recover`.

Mriya attempts the mount at the configured path, `/mriya` by default, and keeps
going when it fails. If the mount fails — for example, because the volume has
no filesystem — the run continues without the cache, which allows graceful
degradation for first-time setups.

The mount is followed by two independent steps, each with its own setting:

1. When `MRIYA_SYNC_CREATE_CACHE_DIRECTORIES` is enabled (the default), Mriya
   attempts to create cache subdirectories under the mount point (`cargo`,
   `rustup`, `target`, `go/pkg/mod`, `go/build-cache`, `pip/cache`, `npm/cache`,
   `yarn/cache`, `pnpm/store`). Creation is attempted only: it runs under the
   same mount-point guard, discards errors, and tolerates a read-only or full
   filesystem, so a toolchain must still cope with a missing directory. The
   directories are created with `sudo mkdir -p`, and Mriya never changes their
   ownership, so they belong to `root`.
2. When `MRIYA_SYNC_ROUTE_BUILD_CACHES` is enabled (the default), Mriya exports
   environment variables in the remote session to route common language caches
   to the volume. These include `CARGO_HOME`, `RUSTUP_HOME`, and
   `CARGO_TARGET_DIR` (Rust/Cargo); `GOMODCACHE` and `GOCACHE` (Go);
   `PIP_CACHE_DIR` (Python/pip); `npm_config_cache`, `YARN_CACHE_FOLDER`, and
   `PNPM_STORE_PATH` (Node tooling). The exports happen only when the
   configured path **is** a mount point at run time: the remote command tests
   it with `mountpoint -q` before exporting anything. An earlier mount can
   satisfy that test, and a path that is not a mount point exports nothing.

Because the mount point and the cache subdirectories are root-owned, a non-root
`ssh_user` cannot necessarily write to them. The default `ssh_user` is `root`,
where this does not arise, but the example configuration above sets `ubuntu`;
with that setting a cache-routed build can fail with a permission error. Either
keep the SSH user as `root`, give the chosen user write access to the mount
point **and** to each cache subdirectory, or set
`MRIYA_SYNC_ROUTE_BUILD_CACHES=false` and place caches manually. Making only
the mount point writable is not enough, because the subdirectories are created
separately and keep root ownership.

### Volume size units

`mriya init` uses a temporary formatter instance and runs `mkfs.ext4` against
the new volume. `MRIYA_INIT_VOLUME_SIZE_GB` and `[init].volume_size_gb` default
to `20`, and Mriya multiplies that number by 1024³ (1,073,741,824). The default
is therefore **20 GiB**, or 21,474,836,480 bytes — not 20 decimal gigabytes.
The configured number is always a count of gibibytes.

Zero is rejected at validation time. `mriya init` has no size flag, so the size
comes from configuration or the environment only.

The example below is illustrative: it requests 50 GiB, or 53,687,091,200 bytes.

<!-- tested-example: init-volume-size -->
```toml
[init]
volume_size_gb = 50
```

The `volume_size_gb` and `MRIYA_INIT_VOLUME_SIZE_GB` identifiers keep their
current spelling. A future rename must retain both as accepted aliases, because
they are part of the configuration surface users already have on disk.

**Requirements:**

- The volume must exist in the same zone as the instance.
- The volume should be formatted with a filesystem (ext4 recommended) before
  first use. The creation path that `mriya init` would run formats it
  automatically, but that path does not currently succeed against Scaleway;
  format the volume through the provider instead.
- Mriya operates on the constraint that a cache volume has one attached
  instance at a time (see [Concurrency](#concurrency); the provider's published
  attach guide states the same-zone rule but not the per-volume limit). Mriya
  has no lock, queue, or retry around this: two concurrent runs that share a
  volume can contend, and an attachment can be rejected after its server has
  already been created, which can leave that stopped server behind. Run one
  `mriya run` per cache volume at a time.

## What the Scaleway backend does now

> Important: the code below exists, but live provisioning is currently blocked.
> The create request still sends `stopped` and, when configured, `cloud_init`,
> and the Instances API rejects both
> ([issue #176](https://github.com/leynos/mriya/issues/176)). Responses for
> SBS-rooted servers also fail to parse after the server exists
> ([issue #177](https://github.com/leynos/mriya/issues/177)). The reports are
> from 7 November 2026 against an earlier revision; no live run of this
> revision has been recorded.

- Resolves an image by label, architecture, and zone using the order described
  under [Run a command remotely](#run-a-command-remotely): the project-scoped
  query applies the label and architecture as provider filters, and the public
  query runs only when that query returns nothing, whether the project has no
  images or none match; among the candidates, the newest available match wins.
- Creates an instance with a routed public IPv4 address and tags `mriya`,
  `ephemeral`, and a per-allocation tag `mriya-alloc-<uuid>`. The server is
  named `mriya-<uuid>` from the same allocation. The instance type is validated
  from the provider's create-server response rather than by a preflight check.
- Creates the server first and, when `SCW_DEFAULT_VOLUME_ID` is configured,
  attaches the cache volume to that stopped server before powering it on. The
  attachment names `volume_type: sbs_volume` for a Block Storage cache. The
  server and volume are recorded in the ownership ledger, so an attachment
  failure reaches cleanup instead of losing the server. After boot, the volume
  is mounted to `/mriya`. The mount is attempted, not guaranteed; see
  [Persistent cache volume](#persistent-cache-volume).
- Polls every five seconds until the instance is running with a public IP, then
  probes TCP port 22. Each of those two waits has its own 300-second budget, so
  the combined readiness phase can run for about ten minutes.
- Cleans up through the ownership-aware sequence described under
  [Resource ownership and cleanup](#resource-ownership-and-cleanup): power off,
  detach retained and borrowed volumes, delete the server, then delete owned
  volumes and public IPs, verifying each postcondition. No current live run
  reaches this path because creation is blocked; see
  [Cleanup: what is and is not verified](#cleanup-what-is-and-is-not-verified).

Cleanup works from the ownership ledger rather than a returned server handle,
so partial provisioning is covered. See
[Cleanup: what is and is not verified](#cleanup-what-is-and-is-not-verified).

Each API request to read or list servers or volumes, create a server or volume,
power an instance on or off, attach or detach a volume, release a public IP, or
delete a resource has a 30-second timeout. That includes the instance read
`mriya init` performs before it detaches the volume, so a hung provider cannot
leave the command waiting indefinitely. If a request times out, Mriya reports a
provider error; check connectivity to the Scaleway API and the instance's
actual state before retrying, as the request may have reached Scaleway even
though its response did not arrive. Image lookup is the exception: it goes
through the Scaleway SDK, which applies no such bound.

The two 300-second readiness deadlines and the 600-second cloud-init deadline
are polling settings, not guarantees about how long a run takes or how long it
is billed. Each deadline is checked before an attempt starts, not while one is
in flight, and a failed attempt is followed by a whole polling interval before
the loop rechecks the deadline. The interval differs by phase: readiness polls
every five seconds, while cloud-init polls every two. A wait that ends in a
timeout can therefore overrun its budget by the in-flight attempt plus one
interval. That overrun has no small fixed ceiling for the public-IP phase,
because one lookup can issue several paginated requests that each carry the
30-second request timeout; the SSH phase is bounded by its 2-second connection
timeout plus the interval. A successful attempt returns before sleeping, so the
extra interval applies only to failed waits.

## Resource ownership and cleanup

Mriya records every provider allocation in an ownership ledger as soon as the
provider confirms it, and writes that ledger to a recovery journal before the
first create request. The journal lives under `MRIYA_STATE_DIR` (or the XDG
state directory, `~/.local/state` by default) in `mriya/runs/`, is written with
mode `0600`, and is replaced atomically after every allocation.

Cleanup is ownership-aware and verifies each postcondition:

1. The server is powered off with the provider's `poweroff` action, and Mriya
   waits until the provider reports `stopped`.
2. Every volume the run must keep — a configured cache (retained) or an
   attachment Mriya did not create (borrowed) — is detached, and the detachment
   is verified by re-reading the server.
3. The server is deleted, and its absence is confirmed by a successful,
   identity-checked listing in the recorded zone and project.
4. Owned volumes and public IPs are deleted through the API that owns each one
   (the Instances API or the Block Storage API) and confirmed absent. A Block
   Storage volume is first waited on until it is no longer `in_use`.

Only resources recorded as owned are deleted. A 404 is treated as evidence,
never as proof: absence is confirmed only by a listing that succeeds and
returns no matching identifier. A 401 or 403 is a failure, reported with the
residual resource identifiers as `kind id@zone (cause)`. Running cleanup again
after it succeeded is safe: confirmed absence counts as success.

If a create request's response never arrives, Mriya reconciles by the
allocation tag within its bounded wait window. When that also finds nothing,
the command fails with `allocation outcome unknown` and keeps the journal, so
`mriya recover` can finish the job later.

## Recovering an interrupted run

<!-- tested-example: recover-command -->
```bash
mriya recover
```

`mriya recover` replays every journal in the state directory. It prints what it
removed, verifies that retained volumes are present and detached, prints the
configuration setting for each retained volume, and exits non-zero if any
resource could not be verified. It never deletes a retained volume. Run it
after a crash, after a second Ctrl+C during cleanup, or whenever `mriya run` or
`mriya init` warns that journals from earlier runs remain.

## Signals and exit codes

`mriya run` and `mriya init` publish SIGINT and SIGTERM through a cancellation
channel, race each awaited step against it, and still run ownership-aware
cleanup. The remote command's child process is terminated when a signal
arrives, so no orphan keeps running on the instance.

| Outcome                                       | Exit status       |
| --------------------------------------------- | ----------------- |
| Remote command succeeded or failed on its own | The remote status |
| SIGINT, resources cleaned up                  | 130               |
| SIGTERM, resources cleaned up                 | 143               |
| Any other failure, including cleanup failure  | 1                 |

A second signal during cleanup stops it and leaves the rest to `mriya recover`;
the message names the journal path.

When a run fails and cleanup also fails, the error keeps all three parts: the
original failure, the remote command's status if it ran, and the cleanup
failure with residual resource identifiers. The command exits 1 either way, so
a leak is never reported as success.

## Running the integration check

The live suite is gated on the `MRIYA_RUN_SCALEWAY_TESTS` environment variable,
not on the Make target. Unless that variable is `1`, `true`, or `yes`, the two
live test binaries skip every scenario, so an unconfigured run provisions
nothing. Setting the variable in a bare `cargo test` also creates real,
billable resources, but only `make scaleway-test` generates a test-run ID and
runs the janitor sweep around the tests. The suite inventories servers,
Instance volumes, Block Storage volumes, and public IPs before and after each
scenario, so an executed scenario checks the cleanup contract rather than only
server disappearance. These scenarios are live evidence only when they actually
run; a skipped scenario is not evidence for or against cleanup.

Other tests in the suite do use the network stack, but only against loopback
servers and local files: the Scaleway request tests point the backend at a stub
HTTP server on the loopback interface, and the sync tests copy files locally.
No test contacts a cloud provider unless the live suite is enabled.

<!-- tested-example: scaleway-test -->
```bash
make scaleway-test
```

The target:

- Requires `uuidgen` and `scw` on `PATH`, failing early when either is absent.
- Generates `MRIYA_TEST_RUN_ID` via `uuidgen`, so every created instance and
  volume carries a `mriya-test-run-<id>` tag.
- Runs `mriya-janitor` before the tests, and again from a shell `EXIT` trap so
  the sweep still happens when the test command fails.
- Sets `MRIYA_RUN_SCALEWAY_TESTS=1` to enable the live suite.

The live suite has two behaviours worth knowing before reading a pass as
broader evidence than it is:

- A missing fixture skips the scenario instead of failing it. Absent
  credentials, or a provider response reporting `permissions_denied`, produce a
  skip with the reason, so an unconfigured checkout reports success without
  provisioning anything.
- Lifecycle verification inventories servers, Instance volumes, Block Storage
  volumes, and public IPs before and after the scenario. It reports a residual
  resource as a failure, and a cleanup failure preserves the original remote
  status in the diagnostic. A skipped scenario still proves nothing; the
  current revision cannot reach this path live because creation is blocked by
  issues 176 and 177.

The underlying `cargo test` uses `--test-threads=1`, which serializes scenarios
within that one invocation. It is not a lock: nothing prevents a second
`make scaleway-test`, or a concurrent `mriya run` that shares a cache volume,
from running at the same time.

The janitor sweeps only resources whose tag matches the current test run. It
deletes tagged servers with `with-volumes=root`, so the implicitly created boot
volume is removed with the server, then tagged Block Storage volumes, and
re-lists both to confirm the sweep is clean; IP addresses are not listed or
checked.

Run the live suite against a **dedicated** Scaleway project. It provisions and
deletes real, billable resources, and the janitor sweeps by tag within the
project the credentials name. Sharing a project with other work risks sweeping
resources that are not part of the test run.

## Cost and resource lifetime

A Mriya run bills for the lifetime of the resources it creates, not for the
duration of the remote command. A two-minute test still pays for provisioning,
boot, sync, and teardown, and providers meter each resource class separately
with their own minimum billing period. Treat any estimate built by summing
command runtimes as a lower bound that is usually far too low.

### What a run creates

From the moment the create-server request is accepted, a run can involve:

- A compute instance, from creation through deletion. Whether the stopped
  interval before power-on is billed depends on the provider and on which
  billing event applies; see
  [Billing minima and granularity](#billing-minima-and-granularity). The sync
  and cloud-init waits that follow power-on are always inside the billed
  interval.
- A root (boot) volume whose type and size Mriya does not choose. See
  [Root storage is implicit](#root-storage-is-implicit).
- A public IP address. Mriya requests a dynamic, routed address, but it does
  not select the billing class the provider allocates, so the applicable rule
  is whatever applies to that allocation.
- Optionally, a retained cache volume, billed from its creation until it is
  deleted — across every run, and while no run is active.
- For `mriya init`, a short-lived formatter instance plus the new volume.

Setup and teardown count. The remote command is only one stage of a longer
sequence: create the stopped server, attach the cache volume, power on, wait
for a public IP and SSH, mount, sync, wait for cloud-init, run the command,
power off, detach retained volumes, delete the server and owned resources, and
verify each postcondition. The readiness and cloud-init deadlines are polling
budgets, not durations to budget for.

### Billing minima and granularity

Scaleway's Billing FAQ[^1] states that each resource is billed separately for a
minimum of 60 minutes, and that each uninterrupted period between a start and a
stop billing event counts as a separate resource. Two distinct five-minute runs
are therefore two separately metered resources, not ten minutes of one. That
minimum applies to every resource class the Billing FAQ lists — compute,
volumes, snapshots, and both IP classes — not only to compute.

The charge interval is separate from the minimum, and it differs by resource
class. The Instances FAQ[^2] describes CPU instances as billed per hour of
uptime and GPU instances per minute, except RENDER-S, which is billed per hour.
Block Storage has its own interval: the Block Storage FAQ[^3] bills volumes by
the hour, based on the provisioned size rather than the data stored. On the
assumption that each started hour is rounded up, a volume retained for 61
minutes on a per-minute GPU instance is billed as two storage hours even though
the compute side is metered per minute. The FAQ does not publish an explicit
rounding rule, so treat that as an assumption rather than a documented
guarantee.

The Billing FAQ and the Instance pricing guide[^4] disagree on when instance
billing starts: the FAQ says power-on, the pricing guide says creation. Confirm
current terms before relying on either for a specific product, and do not
assume another provider uses the same minimum, the same granularity, or the
same start event.

### Root storage is implicit

The create-server request carries no boot-volume type or size, so the provider
decides both. This has two cost consequences:

- The billed capacity is not a capacity the operator selected, because neither
  setting is expressed in configuration.
- The storage tier is not necessarily the one the instance type suggests. A live
  inspection recorded in
  [issue #155](https://github.com/leynos/mriya/issues/155), made on
  7 November 2026 with scratch patches for #176 and #177 so that a server could
  be created, found a 10 GB SBS root volume, with 5.9 GB free after boot, on an
  instance type that also offers local storage.

Root volumes are billed as storage for as long as they exist. The investigation
recorded in [issue #154](https://github.com/leynos/mriya/issues/154), also made
with the #176/#177 scratch patches, observed an SBS root volume surviving
server deletion and remaining billable. The unmodified revision does not reach
that path. This revision records the root volume the provider reports and
deletes it as an owned resource after the server is gone, verifying absence
through the Block Storage or Instances API. That path has loopback and unit
coverage but no live evidence, because creation is blocked. Making boot storage
explicit is tracked in [issue #155](https://github.com/leynos/mriya/issues/155).

### Cache storage is retained and billed

A cache volume is billed from creation until deletion, whether or not a run is
active and whether or not it is attached. Its cost is the capacity times the
storage rate times the **billed** hours. Those hours keep the per-resource
minimum but use the storage granularity rather than the compute one: a volume
kept for ten minutes is still billed for at least `M`, and on an hourly storage
granularity a 61-minute retention is billed as two hours. That last figure is
an arithmetic assumption about hourly metering; the Block Storage FAQ[^3] says
billing is by the hour but does not publish an explicit rounding rule, so
confirm the provider's actual treatment. Beyond that, a cache retained for a
week costs far more than the runs that used it.

Two failure modes extend that lifetime unexpectedly:

- `mriya init` deletes a volume it created if formatting fails, but a volume
  that was formatted and then lost its configuration write remains. The error
  names its ID and zone, and `mriya recover` verifies it, but it stays billed
  until you record or delete it. Volume creation through the Instances API does
  not currently succeed, so this path has scripted coverage only.
- `mriya init --force` replaces the configured ID with a new volume. The
  previously configured volume is not deleted, so both are billed until the old
  one is removed by hand.

### IP addresses

Mriya requests a dynamic, routed public IPv4 address, but it does not choose
the billing class the provider allocates to it. The IP billing page[^5] bills
flexible IPs separately from the resource they are attached to, from
reservation until deletion, whether or not they are attached. The Billing FAQ
instead ties dynamic-IP billing to association with a running instance. Because
Mriya does not assert which type it receives. It records an IP the provider
attributes to the run as owned and deletes it through the Instances API before
confirming absence, but no live run has verified that path because creation is
blocked. Treat the address as potentially billable until cleanup reports it
gone, and check the allocation after a run. Do not assume the assigned type
from the request.

### Worked example: ten short jobs at the per-run minimum

The symbols below let a reader substitute a provider's published rates without
this guide hard-coding a price:

- `N` — number of runs.
- `s` — setup time per run, covering every stage between the create request and
  the command: create, attach, power on, reach SSH, mount, sync, and wait for
  cloud-init. A run without cloud-init contributes nothing for that stage.
- `c` — remote command duration.
- `t` — cleanup time per run: power off, detach, delete requests, and the
  verification polls.
- `M` — the provider's minimum billing period per resource, in minutes.
- `g_compute` — the compute billing granularity, in minutes. It is one hour for
  Scaleway CPU instances and one minute for GPU instances, except RENDER-S.
- `g_storage` — the storage billing granularity, in minutes. It is one hour for
  Scaleway Block Storage.
- `R_vm` — the instance-type rate per billed hour.
- `R_storage` — the storage rate per gibibyte-hour, as published by the
  provider. If a provider publishes its rate per decimal gigabyte instead,
  convert the GiB capacity to that definition before multiplying, or the
  estimate will be off by the 1024³ / 10⁹ ratio.

`M`, both granularities, `s`, `c`, and `t` are all in minutes, so the billed
duration must be divided by 60 before an hourly rate is applied. Per-run billed
compute, in minutes, is `max(M, ceil((s + c + t) / g_compute) * g_compute)`;
total compute cost is `N * (per-run billed compute) / 60 * R_vm`. That form
assumes the creation-time billing event, so it charges the whole of `s`,
including the interval before power-on. It is the conservative estimate. Under
the power-on event, exclude the pre-power-on part of `s` from the sum before
applying the formula, and the remaining interval is what the minimum and
granularity act on.

Root storage and cache storage use a separate `billed_hours`, which is
`max(M, ceil(retained_minutes / g_storage) * g_storage) / 60`. The `ceil` term
is the same rounding assumption as above: each started storage granularity
period is charged in full. Storage keeps the per-resource minimum but uses its
own granularity, so a per-minute compute instance does not make storage
per-minute:

- Per-run root storage is `capacity_GiB * billed_hours * R_storage` over that
  run's own root volume.
- A cache volume is `capacity_GiB * billed_hours * R_storage` over its whole
  lifetime, which usually spans many runs.
- The `mriya init` formatter instance is a run of its own for compute purposes.

Take ten runs of a two-minute command with three minutes of combined overhead:
one minute of setup and two minutes of teardown. Each run measures five
minutes, so 50 minutes of measured lifetime cover 20 minutes of command time.
With `M = 60` minutes and `g_compute = g_storage = 60` minutes, each run is
billed as one hour: the per-run billed compute is
`max(60, ceil((1 + 2 + 2) / 60) * 60)`, which is 60 minutes, and the total
compute cost is `10 * 60 / 60 * R_vm`, which is `10 * R_vm`.

So 20 minutes of command time costs 10 instance-hours of compute — ten times
`R_vm` — before storage or IP charges are added. Halving the command time
barely changes the total, because the minimum dominates; halving the number of
runs halves it. This example uses the Scaleway CPU-instance terms described
above, as of the cited review dates. It does not apply to every provider or
product, and it quotes no price.

### Quoting a price

Any price stated in a Mriya discussion, issue, or document must name:

- the product and instance type;
- the location or zone;
- the currency;
- whether tax is included;
- the date the price was read;
- whether the figure is an estimate or a measured charge.

Prefer a formula and a dated link over a hard-coded number. A price without
those fields is unusable six months later and misleading immediately.

### Cleanup: what is and is not verified

Cleanup is ownership-aware and reaches every outcome that creates a resource:
success, remote failure, readiness or sync failure, cancellation, and partial
provisioning. It follows the sequence under
[Resource ownership and cleanup](#resource-ownership-and-cleanup): power off,
detach retained and borrowed volumes, delete the server, delete owned volumes
and IPs, and verify each postcondition.

Verified in code and by loopback tests:

- Every allocation is recorded in the ledger and journal before the request, so
  cleanup does not depend on a returned server handle. A failure during volume
  validation, attachment, or power-on still reaches cleanup.
- Retained and borrowed volumes are detached and verified before deletion; they
  are never deleted. A configured cache therefore survives cleanup and returns
  to a detached state.
- Owned volumes and public IPs are deleted through the owning API and verified
  absent. A 404 alone is not absence; a successful identity-checked listing
  must return no match. A 401 or 403 is a failure, not absence.
- Repeated cleanup treats confirmed absence as success.
- A cleanup failure preserves the original failure and remote status, reports
  residual identifiers, and produces a failed exit status.
- SIGINT and SIGTERM cancel the active step and still run cleanup; a second
  signal leaves the journal for `mriya recover`. Exit statuses are 130 and 143
  when cleanup completes.
- `mriya init` deletes an unformatted volume it created and leaves a formatted
  volume recoverable by ID when the configuration write fails.

Not verified:

- No live run of this revision has executed cleanup. Server creation is blocked
  by issues 176 and 177, and the earlier probe that observed the raw `DELETE`
  rejection used scratch patches for both. The loopback fake is not provider
  evidence.
- The live suite inventories servers, Instance volumes, Block Storage volumes,
  and public IPs, but it has not run against this revision in this environment.
- `mriya init` cannot currently create a volume because the Instances API no
  longer supports the `b_ssd` creation endpoint
  ([issue #153](https://github.com/leynos/mriya/issues/153)). The ownership
  behaviour above has unit coverage only.
- The janitor used by the live suite remains tag-scoped to one test run and does
  not cover resources created outside it.

Do not rely on Mriya as a cost control without checking the provider console.
Cleanup failures and skips are reported rather than hidden, but a skipped live
scenario proves nothing. Delete cache volumes that are no longer needed.

### Concurrency

Mriya treats a cache volume as attachable by only one instance at a time. That
one-attached-instance limit is a Mriya operating constraint adopted for this
guide, not a provider guarantee: Scaleway's Block Storage attach guide[^6]
states the same availability-zone requirement that this section relies on, but
the guide does not state the per-volume limit, so confirm current behaviour
before relying on it. The same-zone requirement is a provider rule and applies
to every client, not just Mriya.

Mriya enforces nothing on top of it. There is no lock, queue, or retry around
the attachment. Two runs sharing a cache volume can contend, and an attachment
can be rejected after its server already exists. The ownership ledger records
the server before the attachment, so cleanup attempts to delete it, but the
live cleanup path is unverified. Serialize runs that share a volume. When runs
must overlap, give each its own volume: the volume has to be in the instance's
zone, so moving one run to another zone requires a separate volume there rather
than making the shared one attachable.

## Building from source

Building needs `rustup`, which installs the nightly toolchain that
`rust-toolchain.toml` pins, and a C compiler for linking. The repository's
Cargo defaults and the Makefile development targets (`make build`, `make test`,
`make lint` and `make typecheck`) also use the `mold` linker on Linux, so a
Linux development build needs `mold` and a compiler that accepts
`-fuse-ld=mold`: GCC 12.1 or newer, or clang. `make install-build-tools`
installs the pinned `mold` and toolchain, and `make check-build-tools` reports
what is missing; a development target stops with that report instead of falling
back to another linker.

The preflight requires `mold` at exactly the version in `tools/mold/VERSION`
(`2.41.0`) and fails on any other version, so an older distribution release
does not pass. `make install-build-tools` unpacks the pinned release under
`$(BUILD_TOOLS_PREFIX)`, which defaults to `~/.local`. The Makefile puts that
prefix's `bin` first on `PATH`, so every Make target uses the pinned release; a
bare `cargo build` outside Make needs the same directory on `PATH`. The example
reads the variable the Makefile reads, so it follows an override:

<!-- tested-example: build-tools-path -->
```bash
export PATH="${BUILD_TOOLS_PREFIX:-$HOME/.local}/bin:$PATH"
```

A release build (`make release`) needs neither `mold` nor the preflight. It
assigns its own `RUSTFLAGS`, which displaces the configuration's flags, so a
shipped artefact keeps the platform linker. To build with the platform linker
directly, assign an empty `RUSTFLAGS`:

<!-- tested-example: release-platform-linker -->
```bash
RUSTFLAGS="" cargo build --release
```

## Using Mriya as a library

The crate exposes the same behaviour the binary uses, so a program can expand a
`~/` path or resolve cloud-init user-data without going through the CLI. Every
entry point that reads the environment has two forms: the default one reads the
real process environment, and a `_with_env` counterpart takes any
`mockable::Env` so your own tests can inject a value.

<!-- tested-example: library-example -->
```rust
use mriya::sync::{expand_tilde, expand_tilde_with_home, home_from_env};
use mockable::{DefaultEnv, Env};

// The compatibility helper reads the live process environment.
let expanded = expand_tilde("~/.ssh/id_ed25519");

// The pure form does the string work with no I/O, so a test needs no environment.
let explicit = expand_tilde_with_home("~/.ssh/id_ed25519", Some("/home/me"));
assert_eq!(explicit, "/home/me/.ssh/id_ed25519");

// `home_from_env` distinguishes an absent HOME from one that cannot be decoded.
match home_from_env(&DefaultEnv, "~/key") {
    Ok(Some(home)) => println!("home is {home}"),
    Ok(None) => println!("HOME is unset; the tilde is left for ssh"),
    Err(err) => eprintln!("HOME cannot be used: {err}"),
}
```

`expand_tilde` returns the path unchanged when `HOME` is absent or cannot be
decoded, because its signature carries no error. Prefer `home_from_env` when
you need to tell those two cases apart or report the cause; the error type
implements `std::error::Error`, so `?` propagates it in a program whose error
type accepts it. Everything to change when upgrading a dependent is listed in
[Migrating to 0.2.0](migration-0.2.0.md).

[^1]: Scaleway, "Billing FAQ",
    <https://www.scaleway.com/en/docs/billing/faq/>, reviewed 9 September 2025.

[^2]: Scaleway, "Instances FAQ",
    <https://www.scaleway.com/en/docs/instances/faq/>, reviewed 19 December
    2025.

[^3]: Scaleway, "Block Storage FAQ",
    <https://www.scaleway.com/en/docs/block-storage/faq/>, reviewed 17 September
    2025.

[^4]: Scaleway, "Understanding Scaleway Instance pricing",
    <https://www.scaleway.com/en/docs/instances/reference-content/understanding-instance-pricing/>,
    reviewed 19 August 2025.

[^5]: Scaleway, "Understanding billing for Scaleway IP addresses",
    <https://www.scaleway.com/en/docs/ipam/reference-content/understanding-ip-billing/>,
    reviewed 4 November 2025.

[^6]: Scaleway, "How to attach a Block Storage volume to an Instance",
    <https://www.scaleway.com/en/docs/block-storage/how-to/attach-a-volume/>,
    reviewed 21 October 2025.
