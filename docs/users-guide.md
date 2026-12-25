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
- `SCW_DEFAULT_ORGANIZATION_ID` (optional) — filters the project-scoped
  image lookup. Mriya never sends it in a create request: the provider accepts
  precisely one of `project` and `organization` and rejects a body containing
  both, so `SCW_DEFAULT_PROJECT_ID` alone selects the scope for created
  resources.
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
to override discovery. A non-empty value is a required selection: a missing,
unreadable, or malformed file fails the load rather than falling back to
another candidate. Unset the variable, or set it to an empty value, to use
automatic discovery. For the 0.2.0 migration steps for this behaviour, see
[Migrating to 0.2.0](migration-0.2.0.md#required-configuration-selectors-and-diagnostics).

Example `mriya.toml`:

```toml
secret_key = "scw-secret-key-here"
default_project_id = "11111111-2222-3333-4444-555555555555"
ssh_identity_file = "~/.ssh/id_ed25519"
ssh_user = "ubuntu"
```

Configuration file keys are root-level and use the Rust field names, matching
`ortho-config`'s file layer. Do not wrap them in `[scaleway]`, `[sync]`, or
`[init]` tables: those sections are not read, so their values are silently
ignored.

One exception reads a legacy section: `mriya init` still detects
`default_volume_id` inside a `[scaleway]` table for its overwrite guard, even
though `mriya run` ignores the table. If `init` reports an existing volume ID
that is not at the root, look for that legacy key, move it to the root, or
rerun with `--force`.

### SSH paths and remote-shell quoting

`ssh_bin` and `ssh_identity_file` may contain spaces and quote characters.
Mriya passes each value to the SSH client as one argument on both the direct
SSH path and the rsync `--rsh` path, so a key at `/opt/ssh tools/id_ed25519`
does not split. `ssh_bin` names one executable path; it is not a command string
with flags. Use the dedicated settings (`ssh_batch_mode`,
`ssh_strict_host_key_checking`, and `ssh_known_hosts_file`) for SSH flags.

Mriya passes `ssh_known_hosts_file` verbatim as
`-o UserKnownHostsFile=<value>`. OpenSSH parses that value as configuration
text, not as one filename: unquoted whitespace separates filenames, so a path
containing spaces needs inner double quotes. For example:

<!-- tested-example: ssh-known-hosts-quoted-path -->

```toml
ssh_known_hosts_file = '"/home/me/known hosts/mriya_known_hosts"'
```

The TOML literal string keeps the double quotes for OpenSSH. Without them,
OpenSSH reads two filenames and neither names the intended file.

## Configuration validation

Mriya validates all required fields at startup. An absent required key is
reported by the configuration loader, which lists every missing root key in
declaration order together with the environment variables and file keys that
supply them. The binary's report lists only those environment and file routes;
the derived loader's command-line flags are omitted because `mriya run` and
`mriya init` use the handwritten parser. A key that is present but blank passes
that check and is then rejected by Mriya's own validation, whose message names
the value to set:

<!-- tested-example: users-config-missing-field -->

```text
missing Scaleway API secret key: set SCW_SECRET_KEY or add secret_key to mriya.toml
```

Required credentials: `secret_key` and `default_project_id`. The other Scaleway
settings (`default_image`, `default_instance_type`, `default_zone`, and
`default_architecture`) have defaults, but a present blank value is rejected.

Optional sync setting: `ssh_identity_file`. When present it must not be blank;
when absent, SSH falls back to its default key locations.

## File sync semantics

Mriya syncs the working tree with
`rsync -az --delete --filter=":- .gitignore"`, so `.gitignore` patterns act as
transfer filters. Both paths are passed as operands after a `--` terminator, so
a directory whose name begins with `-` is never read as an option. The filter
is not a full implementation of Git's ignore rules, and five differences matter:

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
a fresh VM. `.git` metadata is excluded from transfer: the pattern matches both
a `.git` directory and the `.git` file a linked Git worktree carries, so
neither reaches the guest. An ordinary run never deletes `.git` metadata
already at the destination.

Remote commands execute through the system `ssh` client, and Mriya mirrors the
remote exit code when teardown succeeds. If `cargo test` fails remotely with
exit status 101, the local process will also exit 101. If teardown then fails,
the process exits 1 with the teardown error, and the error text still reports
the remote status (for example, `remote command exited with status 101`) or
says that the command terminated without one. Commands run via `sync_and_run`
automatically `cd` into `MRIYA_SYNC_REMOTE_PATH` before execution, so callers
do not need to prefix their commands with a directory change.

Teardown is structural for every resolved outcome. Readiness, the optional
cache mount, workspace sync, the optional cloud-init wait, the optional hooks
and the workload all run inside one scope, and any error they return is
followed by exactly one teardown attempt. The guarantee does not cover outcomes
that never resolve: a cancelled future, a panic, a killed process or a signal
can end the scope before teardown runs, and a provider may delete an instance
for its own reasons. A teardown failure also cannot prove that nothing billable
remains; check the provider console.

## Run a command remotely

Use `mriya run -- <command>` to provision a VM, sync the working tree, and run
the provided command over SSH. Output streams live to the local terminal using
the system `ssh` client and the configured `rsync` binary. When teardown
succeeds, the CLI exits with the remote command's status code; a teardown
failure exits 1 and reports the teardown error together with the remote status
it preserved. Two less common cases are different. When a remote command is
killed by a signal, the status depends on how the remote shell ran it: with the
default cache-routing preamble the shell forks and reports 128 plus the signal
number (143 for `SIGTERM`, 139 for `SIGSEGV`), and Mriya returns that
unchanged; when the shell instead replaces itself with the command, OpenSSH
reports 255, and Mriya returns 255. If the local `ssh` process itself ends
without an exit status — for example, because a signal terminates it — Mriya
exits with code 1 and reports the missing status.

To override the Scaleway instance type or image for a single run, pass
`--instance-type` and/or `--image`:

```bash
mriya run --instance-type DEV1-M --image "Ubuntu 24.04 Noble Numbat" -- cargo test
```

The Scaleway backend reads the zone's product catalogue and validates the
requested instance type and its architecture before the create request. It then
resolves the image and validates the boot-volume plan against both, so an
impossible combination is refused before any billable resource exists. For
`mriya init`, the preflight runs before the cache volume is created, but
`create` reads the catalogue and image again afterwards; a provider change
between the two reads can still fail the create after the cache exists. Image
labels are resolved for the selected architecture and zone:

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

### Provenance manifest

Pass `--manifest PATH` to write a machine-readable record of the run:

<!-- tested-example: run-manifest -->

```bash
mriya run --manifest mriya-run.json -- cargo test
```

The manifest is JSON, versioned by a `schema` field, and written atomically
after the run finishes, including failure paths. A malformed command line that
names `--manifest` still leaves a partial failure record while keeping the
usage diagnostic and exit status. On Unix it is created with owner-only
(`0600`) permissions and its directory entry is synced; on Windows it uses
default filesystem permissions and sets no private ACL, so the destination
directory must be owner-restricted. It records:

- source identity: the staged tree's SHA-256 digest, file count and size, the
  top-level lockfile and toolchain pins present, and the Git commit, dirty
  state, dirty paths and repository root when the source is a repository;
- the requested image label, instance type, zone, architecture, boot-volume
  type and size, cache volume, run identifier, expiry and cloud-init digest
  (never the payload);
- the created instance's provider identifier and root volume, the image
  identifier Mriya submitted, and the image and commercial type the provider
  reported;
- what the guest reported about its CPU model, CPU count, kernel, architecture,
  memory and its own UTC clock when it was probed;
- every workload invocation's command vector, start and finish timestamps, and
  exit code;
- the outcome and the teardown result.

A dirty tree is visible in `sources[].git.dirty` and
`sources[].git.dirty_paths`. When Git facts cannot be read, `sources[].git` is
`null` and `sources[].git_unavailable_reason` explains why; the tree digest is
still recorded. Configuration values, secrets embedded in configuration, and
command output are deliberately excluded. The command vector is stored
verbatim, so do not pass a secret as a command argument.

A recorded run stages the working tree into a private temporary directory,
transfers exactly that staged tree, and exports three variables into the remote
shell:

- `MRIYA_SOURCE_COMMIT` — the resolved commit, or empty when unknown.
- `MRIYA_SOURCE_DIRTY` — `true`, `false`, or `unknown`.
- `MRIYA_SOURCE_DIGEST` — the staged tree digest.

Staging is a copy, not a point-in-time snapshot: an edit made between staging
and transfer is not included. Submodule refs are refused for `compare`. When
`--manifest` is absent the ordinary run path still performs one filtered
transfer and writes no manifest; the `.git` exclusion described under
[File sync semantics](#file-sync-semantics) applies to both paths.

### Paired comparison on one VM

`mriya compare` runs two named sources alternately on one instance, so hardware
and provider differences stay constant across the comparison:

<!-- tested-example: compare-five-pairs -->

```bash
mriya compare \
  --ref baseline=HEAD~1 \
  --source candidate=. \
  --manifest compare.json \
  -- cargo test --release
```

Exactly two arms are required. `--ref NAME=REF` materializes a committed tree
with `git archive`; `--source NAME=PATH` stages a working tree. A ref that
declares submodules (`.gitmodules` or a gitlink) is refused, and so is a ref
whose archive attributes omit or alter committed content (`export-ignore`,
`export-subst`, `ident` or end-of-line conversion), because the staged tree is
verified against the committed blobs. Ref names must not begin with `-`, and
arm names may contain only ASCII letters, digits, `-` and `_`. `--repo PATH`
selects the repository refs resolve against (default `.`), `--pairs` defaults
to 5 and must be at least 5, and `--manifest` is required.

Odd rounds run A then B; even rounds run B then A. With the default five pairs
the order is A/B, B/A, A/B, B/A, A/B. Each arm is transferred once into
`<remote_path>/<arm>`, and every invocation is printed with its round, position
and arm and recorded in the manifest. The first non-zero exit stops the
comparison, the instance is torn down, and the workload's status is returned.
When cache routing is active, `CARGO_TARGET_DIR` is scoped per arm while the
other caches remain shared; the manifest records that cache configuration. Each
arm destination is resolved on the guest before the cache is mounted, and
revalidated after the mount and before either transfer, even when no cache
volume is attached. Two arms that resolve to the same directory or nested
directories, including through `..` or a remote symlink, are refused before any
transfer, so the second transfer cannot overwrite the first arm's files. When a
cache volume is attached, an arm or remote path that overlaps the cache mount
is likewise refused before any transfer, so the retained cache is not pruned by
an exact transfer.

### Bounded lifetimes

`max_lifetime_minutes` (default 120, valid 1–1440) bounds every run and
comparison. Set the root-level key in `mriya.toml`, or through
`SCW_MAX_LIFETIME_MINUTES`, or override it for one invocation with
`--max-lifetime-minutes`:

<!-- tested-example: users-lifetime-max-minutes -->

```toml
max_lifetime_minutes = 60
```

Before provisioning, Mriya computes a local cancellation deadline and a run
identifier. The manifest records that deadline as `expires_at_unix_seconds`,
and the process gate enforces it. The provider expiry tag is later: the backend
writes the `mriya-expires-<unix-seconds>` tag as the local expiry plus
`EXPIRY_TAG_GRACE_SECONDS` (600 seconds), so the tag is ten minutes later than
the requested expiry and expiry-based cleanup becomes eligible ten minutes
after the requested expiry. The run identifier is sent as an `mriya-run-<id>`
tag.

The local process stops at the next lifecycle step once the lifetime expires or
`Ctrl-C`/`SIGTERM` arrives, then tears the instance down and records `expired`
or `interrupted` in the manifest. Each remote invocation is additionally
bounded in the guest with `timeout` for the remaining lifetime. A process that
is killed outright cannot run that path, which is why the tags exist: the
externally scheduled janitor is the backstop.

If the clock cannot be read while resolving a request expiry, the run or
comparison still fails closed before provisioning. It is returned and recorded
as a failed run rather than as an expiry: the operator diagnostic names the
clock or deadline problem, and the manifest records a fixed failure category so
arbitrary clock error text cannot reach the saved record. If guest path
resolution stops at the declared lifetime, the run or comparison tears the
instance down and records `expired`.

## Boot volume

Choosing an instance type chooses CPU and RAM. It does not, on its own, choose
the disk the instance starts from: Scaleway picks a default that depends on how
the image was named, whether the instance type offers local storage, and the
marketplace image's own type. Mriya therefore resolves the boot volume
explicitly and sends it in the create request.

Set the boot volume through the environment:

- `SCW_BOOT_VOLUME_TYPE` — `l_ssd` (local SSD) or `sbs_volume` (Block Storage).
- `SCW_BOOT_VOLUME_SIZE_GB` — capacity in **decimal gigabytes** (10^9 bytes).

The matching root-level keys in `mriya.toml` set the same values:

```toml
boot_volume_type = "l_ssd"
boot_volume_size_gb = 20
```

Only those two storage types are accepted. The deprecated `b_ssd`, `scratch`,
`unified`, and snapshot identifiers are refused by name rather than silently
mapped onto something else.

### Size units

Three different units appear on this path, and they are not interchangeable:

- `boot_volume_size_gb` and `SCW_BOOT_VOLUME_SIZE_GB` are decimal gigabytes
  (10^9 bytes), matching Scaleway's published examples.
- The provider payload and every API response use plain bytes.
- Mriya's reports state both: `20 GB (20000000000 bytes)`.

The persistent cache volume's `MRIYA_INIT_VOLUME_SIZE_GB` / `volume_size_gb`
setting is a *different* setting and still uses binary gibibytes (1024^3
bytes). Keep the two apart: the boot disk belongs to one instance and is not
retained across runs, while `default_volume_id` names a retained cache volume.
Instance teardown is attempted after every run, but removal of the boot volume
is not yet guaranteed: Scaleway's documentation disagrees about whether a Block
Storage root survives a server delete, and ownership-aware cleanup is tracked
in issue #154.

### Compatibility default

When a profile names neither setting, Mriya applies a documented, deterministic
default rather than guessing per run:

1. If the instance type offers local storage and the image can be booted from
   local storage, use `l_ssd` at the largest capacity both the type's local
   range and its total-local range allow. This mirrors Scaleway's own behaviour
   for a marketplace image ID.
2. Otherwise use `sbs_volume` at the larger of the image's own root size and
   10 GB, rounded up to a whole gigabyte. The 10 GB floor mirrors the
   provider's documented default OS size. The result stays inside Scaleway's
   provider-wide Block Storage range; if the image's own root cannot fit there,
   the request is refused rather than given a disk that cannot boot.

When the type is named but the size is not, local storage still defaults to
that largest allowed capacity and Block Storage still defaults to the larger of
the image root and 10 GB. A named type is never replaced by the other type.

Each defaulted setting is recorded and printed with its own reason, so a
profile that meant to be explicit can see that it was not and why:

```text
boot volume: l_ssd 40 GB (40000000000 bytes) [compatibility default: type, size (local available; type maximum)]
cache volume: none
```

A fully explicit plan prints `[configured]` instead.

### Validation before allocation

Everything below is checked before the create POST. For `mriya run` that means
no billable resource exists yet; `mriya init` checks before creating the cache,
but `create` re-reads the catalogue and image, so a provider change between the
reads can still fail after the cache exists:

- the instance type's published architecture matches the requested one;
- the instance type offers the requested storage type;
- the image's own root volume can back the requested storage type;
- the requested size covers the image's root volume;
- a local size sits inside both the instance type's per-volume local range
  and the range that type applies to the total size of its local volumes, and a
  Block Storage size sits inside Scaleway's provider-wide Block Storage range;
- the size is a multiple of the provider's 512-byte increment.

The total-local range is the instance type's `volumes_constraint`. Scaleway's
own CLI sums only local volumes against it; a Block Storage boot disk is not
counted there, so Mriya applies it to local storage alone.

A request that names a size and type is never silently adjusted. A refusal
names the setting to change, for example:

```text
boot volume of 41000000000 bytes is outside the 20000000000..=40000000000
byte range instance type 'DEV1-S' accepts for l_ssd; set
SCW_BOOT_VOLUME_SIZE_GB inside that range
```

### What a run reports

After the instance exists and before readiness checks begin, both `mriya run`
and `mriya init` print two separate lines to standard error:

```text
boot volume: vol-root l_ssd 20 GB (20000000000 bytes) [configured]
cache volume: vol-cache
```

The boot line comes from the root volume the provider reported, and the cache
line from the configured `default_volume_id`; neither is derived from the
other. A request with no cache prints `cache volume: none`, and a handle with
no recorded root prints `boot volume: unknown` rather than omitting the line.

Mriya also compares the reported root volume with the resolved plan. A provider
substitution in type or size fails the create, and a post-create failure
destroys the server best-effort before reporting the original reason.

`mriya init` resolves this plan before it creates the cache volume, so an
impossible boot configuration leaves no volume behind.

## Cloud-init provisioning

Mriya can pass a cloud-init *user-data* payload through to the provider when
creating the VM. The payload is uploaded after the server is created and before
the server is attached to a cache volume or powered on, so cloud-init applies
it on the very first boot. This allows installation of system packages or other
first-boot provisioning before the remote command starts.

Provide user-data either inline or via a local file:

```bash
mriya run --cloud-init-file ./cloud-init.yml -- jq --version
```

Or inline (handy for short scripts):

```bash
mriya run --cloud-init "#!/bin/sh\necho ready" -- sh -lc 'echo ok'
```

A file path starting with `~/` is expanded through `HOME` before the file is
read:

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

- uploads the payload while the newly created server is stopped, before the
  cache volume is attached and before power-on
- syncs the workspace as usual
- waits for cloud-init to finish (by checking
  `/var/lib/cloud/instance/boot-finished`)
- only then executes the remote command

If the create response does not report `stopped`, or the provider rejects the
upload, Mriya attempts to roll the server back and reports the failure. An
already stopped server is deleted directly. A server whose create response is
not `stopped` is powered off with an advertised action and confirmed stopped
before the delete, because the raw delete is rejected while it runs; it is not
necessarily in the `running` state. The rollback then polls until the server is
gone. If the server disappears while the shutdown is being confirmed, no delete
is sent. If no stop action is advertised or the shutdown times out, the server
is left in place and may remain billable; the error reports
`PowerOffNotAllowed` or the timeout, and a failed rollback reports both the
user-data failure (state check or upload) and the cleanup failure.

Cloud-init settings use `ortho-config` layering with the `SCW_` prefix:

- `SCW_CLOUD_INIT_USER_DATA` — cloud-init user-data content (optional).
- `SCW_CLOUD_INIT_USER_DATA_FILE` — path to a file containing cloud-init
  user-data (optional).

In `mriya.toml`, configure one of the following root-level keys:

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

- `MRIYA_SYNC_SSH_IDENTITY_FILE` (optional) — path to the SSH private key
  file for remote authentication. Supports tilde expansion (e.g.,
  `~/.ssh/id_ed25519`). When unset, SSH falls back to its default key locations.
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
artefacts between runs. When configured, Mriya uploads any cloud-init
user-data, attaches the volume to the newly created, stopped server, and then
powers it on; after boot it attempts to mount the volume at `/mriya`. Place
build caches (such as Cargo's target directory) on this volume to persist
compiled dependencies across runs.

The mount reports its own result. When the remote mount command exits non-zero,
the run continues without the cache and records the cache-restore phase as
unverified; the mount's stderr is forwarded rather than discarded. A mount call
that cannot be started at all is reported as a cache mount failure, not as a
workspace sync failure, because the mount is not part of the transfer. A mount
call that does not complete over SSH — status 255, or no exit status at all —
is a transport failure: the run fails, detaches a configured cache volume, and
then attempts to destroy the instance. If the detach cannot be confirmed, the
instance is retained and no destruction is attempted. If that teardown also
fails, check the provider for a leftover instance, because a failed delete can
leave it running and billable. Syncing over a connection that has already
broken would only produce a later, less informative error.

> Important: `mriya init` is expected to fail against Scaleway today. It calls
> the Instances API volume endpoint with the `b_ssd` type, and Scaleway's
> [changelog](https://www.scaleway.com/en/docs/changelog/) states that creating
> new block volumes through the Instances API has been impossible since
> 30 April 2025. There is no recorded live success for `mriya init`. The
> migration is tracked in
> [issue #153](https://github.com/leynos/mriya/issues/153).

### Use an existing volume

> Important: server creation now omits the `stopped` and `cloud_init` fields
> the Instances API rejects, and configured user-data is uploaded separately
> while the server is stopped. Responses for SBS-rooted servers used to fail to
> parse ([issue #177](https://github.com/leynos/mriya/issues/177)); the current
> local model accepts the shape but has not been verified live.
> Beyond that, attaching a cache `sbs_volume` sends only the volume ID, but the
> Instances API expects a `volume_type` alongside the ID for an existing
> `sbs_volume`. Mriya does not send one for the cache entry, so attaching one
> is expected to be rejected after the server already exists. A classified 4xx
> rejection has cleanup attempted; an ambiguous failure retains the server
> because the cache may be attached, and cleanup can itself fail. The
> procedure below is therefore usable only for
> storage whose type the current payload already matches. Follow
> [issue #153](https://github.com/leynos/mriya/issues/153) for the migration
> that adds the field, and read
> [Cleanup: what is and is not verified](#cleanup-what-is-and-is-not-verified)
> before relying on it.

An existing, formatted volume can be configured without running `mriya init`.
The steps are:

1. Start from a Block Storage volume in the same availability zone as the
   instances. No volume type has verified support for this path: the attachment
   payload sends no `volume_type`, Mriya's own creation code has only ever
   asked for `b_ssd`, and an `sbs_volume` is expected to be rejected as the
   warning above explains. If the volume has no filesystem yet, attach it to a
   temporary instance and run `sudo mkfs.ext4 -F <device>` there, naming the
   device; Scaleway's
   [mount-a-volume guide](https://www.scaleway.com/en/docs/block-storage/how-to/mount-a-volume/)
   covers identifying it. Formatting erases the volume, so confirm the device
   name before running the command. `mriya init` would run the same
   `mkfs.ext4 -F` invocation, but its creation step does not currently succeed.
   Detach the volume from any other server before recording its ID, because
   Mriya treats a volume as attachable by only one instance at a time (see
   [Concurrency](#concurrency)). Then delete the temporary instance, and check
   that its boot volume and any public IP it held are gone too; a leftover
   instance, volume, or address stays billable. Mriya does not check the
   filesystem or the attachment state: an unformatted volume fails to mount,
   the failure's status and stderr are reported, cache routing is then skipped,
   and builds write to the root disk instead.
2. Record its ID in configuration, either by exporting
   `SCW_DEFAULT_VOLUME_ID` with the volume's UUID as its value, or by setting
   root-level `default_volume_id` in `mriya.toml`.
3. Run the build command on the remote host, for example
   `mriya run -- cargo build`.

The scripted request tests assert the current attachment payload, so they
cannot detect the missing field. The rejection itself was observed live on
7 November 2026: attaching a 20 GiB SBS volume failed with
`{"type": "not_found", "resource": "instance_volume", ...}` because the payload
does not declare `volume_type: sbs_volume`
([issue #153](https://github.com/leynos/mriya/issues/153)). That probe used
scratch patches for #176 and #177 so that the attachment path could be reached;
at the time, the unmodified revision failed earlier, at server creation.

### Create and format a volume with `mriya init`

`mriya init` edits only TOML configuration files. If discovery selects a YAML
(`.yaml`, `.yml`) or JSON5 (`.json`, `.json5`) file, the command refuses it
with an error naming the file and its format. Supply a `mriya.toml`. If
`MRIYA_CONFIG_PATH` points at the rejected file, update or unset that override
as well: while it stays in place, discovery keeps selecting the non-TOML file
and the command refuses again. A selected path that is not valid UTF-8 is
refused as well: `mriya init` reports the error and leaves the project file
untouched.

`mriya init` is intended to create and format a volume in the configured zone
and write the new volume ID into `mriya.toml`, but its creation call does not
currently succeed against Scaleway, as described above. Use
`mriya init --force` to replace an existing configured volume ID. If
`SCW_DEFAULT_VOLUME_ID` is set, the environment value overrides the file on
every run, so `init` refuses even with `--force`; unset the variable and rerun
to replace the recorded volume. A variable that is set but blank is rejected
rather than treated as unset. Once the formatter instance handle exists, any
later failure — including the instance read it performs before detaching the
volume — makes the command run its teardown policy before reporting the error.
That policy attempts a detach and then a destroy. It retains the helper when
the detach cannot be confirmed after failed work; after formatting succeeds, a
failed detach still attempts to destroy the helper, and that destroy can fail.
It adds a note when the teardown also fails. A teardown failure leaves the
server's final state unknown: the delete may have succeeded before the poll
failed, or the server may still exist and be billable, so check the provider
console. A failure during instance creation itself, after the server request
succeeds but before a handle is returned, is attempted as a cleanup when the
response still names the server. When work fails, including during readiness or
formatting, the helper is deliberately retained if its detach fails. After
formatting succeeds, a failed detach still attempts to destroy the helper, so
the provider may delete the attached cache volume with it and the destroy can
fail. The cleanup itself can fail, and a response whose identifier cannot be
recovered can also leave one behind. `mriya init` sends no explicit
volume-delete request either: a failed run can leave an unrecorded volume that
only manual cleanup removes, because the janitor sweeps only resources carrying
a `mriya-test-run-<id>` tag.

Mriya attempts the mount at the configured path, `/mriya` by default, and keeps
going when it fails. If the mount fails — for example, because the volume has
no filesystem — the run continues without the cache, which allows graceful
degradation for first-time setups.

A recorded run's exact transfer deletes remote entries the staged tree does not
contain. Before the cache is mounted, Mriya rejects a transfer destination that
equals or sits inside the configured cache mount, after normalizing `..`
components and resolving the paths on the guest, and it revalidates the
resolved destination after the mount before the exact transfer, so a remote
symlink cannot route the transfer into the retained cache. A post-mount overlap
is refused before any transfer and the instance is torn down, leaving the cache
intact.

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
the new volume. `MRIYA_INIT_VOLUME_SIZE_GB` and root-level `volume_size_gb`
default to `20`, and Mriya multiplies that number by 1024³ (1,073,741,824). The
default is therefore **20 GiB**, or 21,474,836,480 bytes — not 20 decimal
gigabytes. The configured number is always a count of gibibytes.

Zero is rejected at validation time. `mriya init` has no size flag, so the size
comes from configuration or the environment only.

The example below is illustrative: it requests 50 GiB, or 53,687,091,200 bytes.

<!-- tested-example: users-init-volume-size -->

```toml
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

> Important: the create request omits `stopped` and `cloud_init`, which the
> Instances API rejected as extra keys
> ([issue #176](https://github.com/leynos/mriya/issues/176)), and the provider
> returns a newly created server stopped. Configured user-data is uploaded
> separately before attachment and power-on. SBS-rooted create and list
> responses are decoded with a local model that tolerates their missing volume
> `name` and null size ([issue
> #177](https://github.com/leynos/mriya/issues/177)); the tests use
> reconstructed fixtures, and no live run of this revision has confirmed the
> shape because this environment has no Scaleway credentials.

- Reads the zone's product catalogue, then resolves an image by label,
  architecture, and zone using the order described under
  [Run a command remotely](#run-a-command-remotely): the project-scoped query
  applies the label and architecture as provider filters, and the public query
  runs only when that query returns nothing, whether the project has no images
  or none match; every image-list page is read, and the newest available match
  wins.
- Validates the boot-volume plan against the catalogue entry and the image.
- Creates an instance with a routed public IPv4 address, an explicit
  `volumes["0"]` boot entry, and tags `mriya` and `ephemeral`.
- Uploads configured cloud-init user-data as raw text to the instance's
  `cloud-init` key when the create response reports `stopped`, before
  attachment and power-on. An already-stopped server with a rejected upload is
  deleted directly. A create response that is not `stopped` is rolled back by
  powering the server off with an advertised action, confirming it stopped,
  deleting it, and polling until it is gone; a server that disappears during
  the shutdown is not deleted, and a server with no stop action or a timed-out
  shutdown is left in place. A failed rollback reports both errors.
- Reads the root volume back — the size of a Block Storage root comes from the
  Block Storage API — and compares it with the plan.
- Creates the server first and, when `SCW_DEFAULT_VOLUME_ID` is configured,
  attaches the cache volume to that stopped server before powering it on. An
  attachment failure at this point is the pre-handle case described under
  [Cleanup: what is and is not verified](#cleanup-what-is-and-is-not-verified).
  After boot, the volume is mounted to `/mriya`. The mount is attempted, not
  guaranteed; see [Persistent cache volume](#persistent-cache-volume).
- Polls every five seconds until the instance is running with a public IP, then
  probes TCP port 22. The backend's public-IP and TCP waits use their own
  300-second settings.
- After the port accepts a connection, runs `true` over SSH as the configured
  `MRIYA_SYNC_SSH_USER`, presenting `MRIYA_SYNC_SSH_IDENTITY_FILE` (or SSH's
  default identities when none is configured). A first-boot script can install
  the account's key several seconds after the port opens, so authentication
  failures are retried every five seconds inside the remaining part of a
  300-second bootstrap budget that starts before the backend readiness wait,
  rather than failing the run immediately. If no probe authenticates in time,
  the run fails with an error naming the user, host and port, the identity
  presented, the number of attempts, and the last exit status and stderr.
  `mriya init` runs the same gate before it formats the volume.
- Sends a delete request for the instance and polls until the API no longer
  lists it, failing when the server is still listed at the deadline. A live
  probe using the #176/#177 scratch patches found the raw `DELETE` rejected
  while the server was running, leaving it up
  ([issue #154](https://github.com/leynos/mriya/issues/154)); at the time, the
  unmodified revision could not reach this path because creation failed. With
  #176 landed it does reach the path, but whether the raw delete succeeds for a
  running server remains unverified. A failure inside the post-handle work
  scope attempts to detach the cache before destroying the instance, but the
  final teardown after a completed run does not; an ambiguous cache-attachment
  failure during provisioning retains the server instead. Scaleway's
  [Block Storage FAQ](https://www.scaleway.com/en/docs/block-storage/faq/)
  warns that an API deletion can delete attached volumes and advises detaching
  first. Cache survival through teardown is unverified.

Teardown verification stops at server disappearance. Mriya does not inventory
attached storage or public IP addresses, and a failure between a successful
create request and the returned handle leaves a server that it cannot destroy.
See
[Cleanup: what is and is not verified](#cleanup-what-is-and-is-not-verified).

Every Scaleway API request — including product-catalogue and image lookup,
instance reads and lists, server or volume creation, cloud-init user-data
upload, power-on, volume attach or detach, and deletion — has a 30-second
timeout. That includes the instance read `mriya init` performs before it
detaches the volume, so a hung provider cannot leave the command waiting
indefinitely. If a request times out, Mriya reports a provider error; check
connectivity to the Scaleway API and the instance's actual state before
retrying, as the request may have reached Scaleway even though its response did
not arrive. A rejected provider response includes the HTTP status and the
response body when it is readable, or an explicit unreadable-body detail when
it is not.

The 300-second public-IP deadline, the 300-second TCP readiness deadline and
the 600-second cloud-init deadline are polling settings, not guarantees about
how long a run takes or how long it is billed. The public-IP and TCP waits each
keep their own independent 300-second limit, and the orchestrator also caps the
whole bootstrap at a 300-second budget started before those waits. A backend
wait that outlives that budget fails the run and attempts to destroy the
instance, detaching a configured cache volume first and retaining the instance
when the detach fails. Whatever time the backend waits use reduces the budget
left for authentication.

Each TCP and cloud-init deadline is checked before an attempt starts, not while
one is in flight, and a failed attempt is followed by a whole polling interval
before the loop rechecks the deadline. The interval differs by phase: readiness
polls every five seconds, while cloud-init polls every two. A TCP wait that
ends in a timeout can therefore overrun its budget by the in-flight attempt
plus one interval. That overrun has no small fixed ceiling for the public-IP
phase, because one lookup can issue several paginated requests that each carry
the 30-second request timeout; the SSH phase is bounded by its 2-second
connection timeout plus the interval. A successful attempt returns before
sleeping, so the extra interval applies only to failed waits.

The authentication gate computes one absolute deadline when it starts, gives
each probe the remaining budget as its own deadline, and never starts a probe
once that budget is spent. It sleeps for the smaller of the five-second
interval and the remaining budget. With the process-backed runners, a probe
still running at the deadline is stopped, so the gate cannot overrun by a whole
interval the way the TCP loop can. A runner that ignores per-call deadlines
cannot be interrupted; the gate rejects a success it returns after the deadline
but still has to wait for the call to return.

## Running the integration check

The live suite is gated on the `MRIYA_RUN_SCALEWAY_TESTS` environment variable,
not on the Make target. Unless that variable is `1`, `true`, or `yes`, the two
live test binaries skip every scenario, so an unconfigured run provisions
nothing. Setting the variable in a bare `cargo test` also creates real,
billable resources, but only `make scaleway-test` generates a test-run ID and
runs the janitor sweep around the tests.

Other tests in the suite do use the network stack, but only against loopback
servers and local files: the Scaleway request tests point the backend at a stub
HTTP server on the loopback interface, and the sync tests copy files locally.
No test contacts a cloud provider unless the live suite is enabled.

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
- Lifecycle verification checks that the server disappears from the provider's
  listing. It does not check volumes or IP addresses. See
  [issue #154](https://github.com/leynos/mriya/issues/154).

The underlying `cargo test` uses `--test-threads=1`, which serializes scenarios
within that one invocation. It is not a lock: nothing prevents a second
`make scaleway-test`, or a concurrent `mriya run` that shares a cache volume,
from running at the same time.

In its default test-run mode, the janitor sweeps only resources whose tag
matches the current test run. It deletes tagged servers with
`with-volumes=none`, then tagged Block Storage volumes, and re-lists both to
confirm the sweep is clean; IP addresses are not listed or checked.

### Expiry sweep

`mriya-janitor --expired` is the independent backstop for instances whose
process died. It selects servers tagged `mriya`, `ephemeral` and an expiry tag
in the past, stops the guest, detaches every non-root volume so retained caches
survive, deletes the server with `with-ip=true`, `with-volumes=all`,
`force-shutdown=true` and `--wait`, then re-lists servers and root volumes and
exits non-zero if anything remains. A server whose root volume is the
configured excluded volume is skipped rather than deleted. A server whose cache
cannot be detached is skipped and reported rather than deleted with the cache.
Before a server is deleted, its boot volume is tagged with the run's ownership
tags, so a root that survives (or a sweep that is interrupted after deleting
the server) is still attributable; later sweeps reclaim tagged orphan volumes
that no surviving server still lists as attached, and report the owning run
from the volume tag even when the original server is gone. This differs from
the default test-run mode's `with-volumes=none`: the expiry sweep removes the
root volume too, after detaching the retained caches. If a surviving server's
attached volumes cannot be read, the sweep protects every volume and exits
non-zero rather than reporting success. `--dry-run` reports the matched servers
and orphan volumes without deleting anything.

<!-- tested-example: janitor-expired -->

```bash
mriya-janitor --expired --dry-run
```

Schedule the real sweep from a systemd timer or cron. It needs only the project
identifier (`--project-id` or `SCW_DEFAULT_PROJECT_ID`); `--test-run-id` is
required only in the default test-run mode.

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
- A root (boot) volume whose type and size Mriya resolves explicitly. See
  [Root storage is explicit](#root-storage-is-explicit).
- A public IP address. Mriya requests a dynamic, routed address, but it does
  not select the billing class the provider allocates, so the applicable rule
  is whatever applies to that allocation.
- Optionally, a retained cache volume, billed from its creation until it is
  deleted — across every run, and while no run is active.
- For `mriya init`, a short-lived formatter instance plus the new volume.

Setup and teardown count. The remote command is only one stage of a longer
sequence: create the stopped server, upload user-data when configured, attach
the cache volume, power on, wait for a public IP and SSH, mount, sync, wait for
cloud-init, run the command, request deletion, and poll for the server to
disappear. The readiness and cloud-init deadlines are polling budgets, not
durations to budget for.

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

### Root storage is explicit

The create-server request carries an explicit `volumes["0"]` entry, so the
boot-volume type and size are the resolved plan rather than provider defaults.
This has two cost consequences:

- The billed capacity is the plan's size. When the profile names neither
  setting, Mriya prints the compatibility default it chose and why, so a run
  never silently buys an unstated capacity.
- The storage tier is the plan's type (`l_ssd` or `sbs_volume`), not a tier
  inferred from the image label.

A historical live inspection recorded in
[issue #155](https://github.com/leynos/mriya/issues/155), made on
7 November 2026 with scratch patches for #176 and #177 so that a server could
be created, found the provider's implicit 10 GB SBS root volume, with 5.9 GB
free after boot, on an instance type that also offers local storage. That
observation motivated this change; the explicit plan is what this revision
sends.

Root volumes are billed as storage for as long as they exist. The investigation
recorded in [issue #154](https://github.com/leynos/mriya/issues/154), also made
with the #176/#177 scratch patches, observed an SBS root volume surviving
server deletion and remaining billable. With #176 landed this revision reaches
that path. Explicit boot storage is implemented here; ownership-aware deletion
is tracked in [issue #154](https://github.com/leynos/mriya/issues/154).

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

- `mriya init` never deletes the volume it creates. If a later step fails, the
  volume exists with no configuration entry pointing at it, and nothing sweeps
  it unless it carries a test-run tag.
- `mriya init --force` replaces the configured ID with a new volume. The
  previously configured volume is not deleted, so both are billed until the old
  one is removed by hand.

### IP addresses

Mriya requests a dynamic, routed public IPv4 address, but it does not choose
the billing class the provider allocates to it. The IP billing page[^5] bills
flexible IPs separately from the resource they are attached to, from
reservation until deletion, whether or not they are attached. The Billing FAQ
instead ties dynamic-IP billing to association with a running instance. Because
Mriya does not assert which type it receives, treat the address as potentially
billable beyond the server's own lifetime and check the allocation after a run.
Do not assume the assigned type from the request.

### Worked example: ten short jobs at the per-run minimum

The symbols below let a reader substitute a provider's published rates without
this guide hard-coding a price:

- `N` — number of runs.
- `s` — setup time per run, covering every stage between the create request and
  the command: create, attach, power on, reach SSH, mount, sync, and wait for
  cloud-init. A run without cloud-init contributes nothing for that stage.
- `c` — remote command duration.
- `t` — teardown time per run: delete request plus polling.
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

Whenever provisioning has returned a server handle, Mriya attempts teardown. A
resolved outcome normally deletes the server and polls until the provider stops
listing it. A failed cache detach deliberately retains it, except for
`mriya init` after formatting succeeds, where init still attempts to destroy
the helper, the provider may delete the attached cache volume, and the destroy
can fail; cancellation, a panic or a signal can also prevent the attempt. That
is the extent of the guarantee:

- Teardown is **attempted** whenever the workflow resolves with a server
  handle, and a teardown failure is reported rather than swallowed. A cancelled
  future, a panic or a signal can end the scope before teardown runs, and a
  failed cache detach deliberately retains the instance without a delete
  attempt, except for `mriya init` after formatting succeeds, where init
  attempts the destroy, which can fail, and the attached volume may be lost. In
  the reported probe, which used scratch patches for #176 and #177 to reach
  teardown, the raw `DELETE` was rejected with `precondition_failed` while the
  server was running, so that server stayed up. At the time, the unmodified
  revision failed earlier at creation; with #176 landed this revision reaches
  the teardown path, so whether its delete attempt succeeds for a running
  server is unverified
  ([issue #154](https://github.com/leynos/mriya/issues/154)). Mriya now
  installs listeners for `SIGINT` and `SIGTERM`: the first signal sets a
  cancellation flag that is checked between lifecycle steps, so the normal
  teardown runs before the process reports `interrupted`; a second signal exits
  immediately. The delete itself is still the raw request described above, so
  ownership-aware cleanup remains the subject of that issue.
- Ordinary teardown does not detach the cache volume before deleting the
  server. Scaleway's
  [Block Storage FAQ](https://www.scaleway.com/en/docs/block-storage/faq/)
  warns that an API deletion can delete attached volumes and advises detaching
  first, so cache survival through teardown is unverified; Mriya may destroy
  the cache, and the tests cannot observe it either way. The failed-create path
  is different: it detaches the cache before the server may be deleted, and
  keeps the server running when it cannot prove the detach.
- Verification covers server disappearance only. Attached storage and public IP
  addresses are not inventoried, so a residual volume or address will not be
  reported by this teardown path. See
  [issue #154](https://github.com/leynos/mriya/issues/154). The expiry sweep
  does inventory the root volume it observed: the boot volume is tagged before
  the server is deleted, a root that survives is deleted by that recorded
  identifier in the same sweep, and a residual or later tagged orphan is
  reported with the run tag that owned it.
- If provisioning fails after the create request succeeded, the backend
  attempts to delete the server before returning the error, including a
  root-volume verification failure. It deliberately keeps the server, and names
  it in the error, when the cache volume may still be attached: an ambiguous
  attachment failure (5xx or a transport error) or a failed detach. When a 2xx
  response cannot be decoded but still names its server, the error carries that
  identifier and zone and a delete is attempted. Two cases can still leave a
  server behind: a response whose body cannot be read at all, and one whose
  identifier cannot be recovered. Neither can be addressed, so Mriya says the
  server was not cleaned up instead of guessing a target. A body that cannot be
  read at all is the same case: no identifier survived. An SBS root volume can
  also outlive a deleted server; that remains tracked in
  [issue #154](https://github.com/leynos/mriya/issues/154).
- A failed `mriya init` leaves its created volume unrecorded; see
  [Cache storage is retained and billed](#cache-storage-is-retained-and-billed).
- The janitor used by the live test suite is tag-scoped to a single test run
  and does not cover resources created outside it.

Do not rely on Mriya as a cost control. Check the provider console for retained
resources periodically, including after runs that reported success, because a
root volume can outlive its server silently. Delete cache volumes that are no
longer needed.

### Concurrency

Mriya treats a cache volume as attachable by only one instance at a time. That
one-attached-instance limit is a Mriya operating constraint adopted for this
guide, not a provider guarantee: Scaleway's Block Storage attach guide[^6]
states the same availability-zone requirement that this section relies on, but
the guide does not state the per-volume limit, so confirm current behaviour
before relying on it. The same-zone requirement is a provider rule and applies
to every client, not just Mriya.

Mriya enforces nothing on top of it. There is no lock, queue, or retry around
the attachment. Two runs sharing a cache volume can contend. An attachment
rejected with a 4xx response after its server exists has cleanup attempted,
while an ambiguous failure (5xx or a transport error) deliberately retains the
server because the cache may be attached. Serialize runs that share a volume.
When runs must overlap, give each its own volume: the volume has to be in the
instance's zone, so moving one run to another zone requires a separate volume
there rather than making the shared one attachable.

## Measuring backend cost per completed gate

A published VM-hour rate does not say what a finished build or test costs.
Provisioning, cache restoration, linking, and the provider's own billing
granularity can each dominate a short run, and a nominal vCPU count is not a
throughput measurement.

`mriya-bench` implements the protocol in
[Backend cost benchmark protocol](backend-cost-benchmark-protocol.md) in three
subcommands, separated by what they can cost.

### Check a campaign without spending

`mriya-bench validate` reads a campaign file and reports every defect it finds.
It never contacts a provider and needs no credentials.

<!-- tested-example: bench-validate -->

```bash
mriya-bench validate results.jsonl
```

A clean file prints one summary line:

<!-- tested-example: bench-validate-output -->

```plaintext
example-2026-11-26: 1 runs, 7 phases, 1 campaign header
```

A defective file prints one line per defect and exits 1. A file with no run
records is defective rather than empty-but-acceptable, because it cannot
support any claim.

### Price a campaign against a dated sheet

`mriya-bench report` prices one or more validated campaign files against a TOML
price sheet and prints the comparison. It is equally offline. Pass several
files to compare separately produced provider campaigns; the records merge into
one comparison, provided no run identifier is reused.

<!-- tested-example: bench-report -->

```bash
mriya-bench report scaleway.jsonl hetzner.jsonl \
  --price-sheet benchmarks/price-sheet.example.toml
```

Every rate in a sheet carries its source and the date it was read, and a
provider quoting in a different currency needs a declared conversion rate under
`[fx.<CODE>]`. Without one, the report refuses to price that provider rather
than adding two currencies together.

Two figures are printed for every result, each per completed gate:

- **Marginal cost per completed gate** is what one more identical gate costs
  once the plan and its included usage are already paid for.
- **Total-account cost per completed gate** is the campaign's total-account
  cost, including a plan's monthly price, divided by its completed gates.

The two differ exactly when a platform charges for a plan. The report prints
both, and shows the compute time a plan absorbed, rather than printing one
number under two headings.

The report refuses to compare work that is not equal. A different command,
revision, or architecture is reported as a comparability problem, a mixed CPU
and GPU set is refused outright, and differing cache classes are printed as a
capability difference instead of being averaged away.

### Run a paid campaign

`mriya-bench run` is the only route that allocates resources, and it is
deliberately hard to start by accident. It refuses unless both of the following
hold:

- `MRIYA_BENCH_ENABLE_PAID_RUNS` is set to `1`. The value `true`, `yes`, or `0`
  is refused.
- The campaign file declares `max_spend_micros`, `max_attempts`, and
  `max_attempt_nanos`, and its attempts fit inside them.

<!-- tested-example: bench-run -->

```bash
MRIYA_BENCH_ENABLE_PAID_RUNS=1 \
  mriya-bench run \
  --campaign benchmarks/campaign.example.toml \
  --out results.jsonl
```

The harness runs one instance at a time and holds a campaign-scoped lock, so
two invocations that share a campaign identifier cannot both allocate. It
refuses an output file that already holds records, because a campaign file must
begin with exactly one header. It sweeps for resources left by an earlier run
of the same campaign before it allocates anything, appends each record as soon
as it exists, and stops at the first cleanup doubt. The sweep uses the campaign
identifier as the resource tag, and the backend tags its instances with that
same identifier, so the sweep can actually find the campaign's own leftovers.

On a doubt — a failed attempt, an unverified teardown, or a sweep that could
not run — it appends a residual record naming the provider and every identifier
it could not verify gone, then stops. A retained cache volume is never deleted
by a campaign teardown.

The limits are checked against the plan before any allocation: an attempt whose
declared lifetime exceeds `max_attempt_nanos`, or whose declared estimate would
take the campaign past `max_spend_micros`, is refused. They are declared
limits, not a hard kill: an attempt that overruns its estimate is stopped by
the operator, and the campaign's next pre-sweep is what finds and removes what
it left behind.

The equivalent Make routes are `make bench-validate`, `make bench-report`, and
`make bench-campaign BENCH_CAMPAIGN=... BENCH_RESULTS=...`. Only the last one
allocates, and none of them is part of `make all`, `make test`, or any CI job.

### Opt-in boot-volume live check

`make scaleway-test` proves create → wait → destroy. It does not prove that the
root volume the provider created is the disk the plan asked for, because a
provider default can satisfy a create. The boot-volume check does, and it is
separate because it creates real servers of the shapes you name.

List the cases in `MRIYA_TEST_BOOT_CASES` as
`instance_type:volume_type:size_gb` triples separated by semicolons, then run:

```bash
MRIYA_TEST_BOOT_CASES='DEV1-S:l_ssd:20;DEV1-S:sbs_volume:20' \
  make scaleway-boot-test
```

The target sets `MRIYA_RUN_SCALEWAY_BOOT_TESTS=1`, generates
`MRIYA_TEST_RUN_ID` via `uuidgen`, and runs `mriya-janitor` before and after,
so leaked resources are swept even when the check fails.

When enabled, the check never skips silently. Missing credentials, an
unreadable configuration, a provider permission error, or an empty case list is
a failure. For each case it clears the cache volume, sets the boot type and
size, creates the server, compares the handle's record with the resolved plan,
and independently re-reads the server and — for Block Storage — the Block
Storage volume to compare identifier, type, and size. The comparison is against
the provider's reported volume capacity; it does not measure the filesystem's
usable capacity, which the guest controls after formatting.

Every created server is destroyed even when an assertion fails. The captured
root volume is then checked for survival: if it remains, the check deletes it
by its captured identifier and prints a note pointing at issue #154, which
tracks ownership-aware boot-volume cleanup. Cleanup failures are reported
separately from assertion failures, and the run ends with an executed-case
summary.

```text
boot-volume live check: 2 case(s) executed, 0 assertion failure(s), 0 cleanup error(s)
```

## Building from source

Building needs `rustup`, which installs the nightly toolchain that
`rust-toolchain.toml` pins, and a C compiler for linking. The repository's
Cargo defaults and the Makefile development targets (`make build`, `make test`,
`make lint` and `make typecheck`) also use the `mold` linker on Linux, so a
Linux development build needs `mold` and a compiler that accepts
`-fuse-ld=mold`: GCC 12.1 or newer, or clang. `make install-build-tools`
installs the pinned `mold` and toolchain, and `make check-build-tools` reports
what is missing; a development target stops with that report instead of falling
back to another linker. The application builds on Rust 1.89.0; running the full
test suite needs Rust 1.95. See
[the developers' guide](developers-guide.md#compiler-floor).

The preflight requires `mold` at exactly the version in `tools/mold/VERSION`
(`2.41.0`) and fails on any other version, so an older distribution release
does not pass. `make install-build-tools` unpacks the pinned release under
`$(BUILD_TOOLS_PREFIX)`, which defaults to `~/.local`. The Makefile puts that
prefix's `bin` first on `PATH`, so every Make target uses the pinned release; a
bare `cargo build` outside Make needs the same directory on `PATH`. The example
reads the variable the Makefile reads, so it follows an override:

```bash
export PATH="${BUILD_TOOLS_PREFIX:-$HOME/.local}/bin:$PATH"
```

A release build (`make release`) needs neither `mold` nor the preflight. It
assigns its own `RUSTFLAGS`, which displaces the configuration's flags, so a
shipped artefact keeps the platform linker. To build with the platform linker
directly, assign an empty `RUSTFLAGS`:

```bash
RUSTFLAGS="" cargo build --release
```

## Using Mriya as a library

The crate exposes the same behaviour the binary uses, so a program can expand a
`~/` path or resolve cloud-init user-data without going through the CLI. Every
entry point that reads the environment has two forms: the default one reads the
real process environment, and a `_with_env` counterpart takes any
`mockable::Env` so your own tests can inject a value.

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
[Migrating to 0.2.0](migration-0.2.0.md), including the root-level
configuration shape, the `mriya init` volume-ID rules, the library API changes
introduced by the volume-ID source type, and the removal of the Scaleway SDK
error conversion and its effect on `ScalewayBackendError::Provider` messages.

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
