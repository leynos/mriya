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

<!-- tested-example: users-config-example -->

```toml
secret_key = "scw-secret-key-here"
default_project_id = "11111111-2222-3333-4444-555555555555"
ssh_identity_file = "~/.ssh/id_ed25519"
ssh_user = "root"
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

`ssh_identity_file` is optional. When present it must not be blank and is
checked for readability before allocation; when absent, SSH falls back to its
default key locations. The access mode is chosen by `ssh_access`, described
under [SSH access](#ssh-access).

## SSH access

Mriya needs a working login route to the instance it provisions. Choose the
route with `MRIYA_SYNC_SSH_ACCESS` or the root-level `ssh_access` key in
`mriya.toml`. The default is `project-key`.

- `project-key` — authenticate with an SSH key already registered on the
  Scaleway project and the matching private key held locally or in the local
  SSH agent. Before any billable operation, Mriya asks the Scaleway IAM API
  whether the project has at least one enabled key. Finding one proves only
  that the provider holds a key; it does not prove the key reaches the instance
  or that the local SSH client has the matching private key.
- `ephemeral` — Mriya generates a per-invocation Ed25519 key pair before
  allocation, installs the public key through a first-boot shell script in the
  instance's cloud-init user-data, and presents only the generated private key.
  The call ignores OpenSSH configuration files with `-F none` and sets
  `IdentitiesOnly=yes`, so neither the operator's SSH configuration nor agent
  identities can join the attempt. The temporary private key is removed after
  teardown. This route needs no registered project key and no IAM permission.
- `external` — the operator installs keys another way, for example in a custom
  image or their own cloud-init user-data. Mriya skips the project-key listing
  and lets `ssh` use `ssh_identity_file` or its default identities.

`ssh_identities_only` (environment `MRIYA_SYNC_SSH_IDENTITIES_ONLY`) adds
`-o IdentitiesOnly=yes` to every SSH and rsync call when set to `true`. It
defaults to `false`; `ephemeral` always enables it so agent keys cannot exhaust
the server's `MaxAuthTries`.

`ephemeral` cannot be combined with `ssh_identity_file`. A configuration that
sets both is rejected before allocation, naming both settings; unset
`ssh_identity_file` or choose `project-key` or `external`.

### Gate outcomes and messages

The `project-key` gate runs before `mriya run` creates an instance and before
`mriya init` creates a cache volume or runs preflight. `ephemeral` and
`external` make no key-listing request.

- At least one enabled project key: the gate passes.
- No enabled project key: the run fails before allocation with
  `no project SSH key is registered for this project; register a project SSH
  key, set MRIYA_SYNC_SSH_ACCESS=ephemeral, or set
  MRIYA_SYNC_SSH_ACCESS=external if you install keys another way`.
- The listing could not be read, for example because the API key is forbidden
  from listing keys, the provider returned an error, or the response could not
  be decoded: the run fails before allocation with
  `cannot confirm a project SSH key before allocation: <detail>; set
  MRIYA_SYNC_SSH_ACCESS=ephemeral, grant the API key the SSHKeysReadOnly
  permission, or set MRIYA_SYNC_SSH_ACCESS=external if you install keys another
  way`
  for a forbidden listing, and with the same opening and detail followed by
  `set MRIYA_SYNC_SSH_ACCESS=ephemeral, or set MRIYA_SYNC_SSH_ACCESS=external
  if you install keys another way`
  for an unavailable, undecodable, or inconsistent listing. This message never
  claims that the project has no keys.

A forbidden listing therefore stops the run before any billable resource
exists. Set `MRIYA_SYNC_SSH_ACCESS=ephemeral`, set
`MRIYA_SYNC_SSH_ACCESS=external`, or grant the API key `SSHKeysReadOnly`.

The gate introduces a behaviour change for restricted API keys: a key that
previously worked because a project SSH key was registered now fails the default
`project-key` gate unless it can list keys. Set
`MRIYA_SYNC_SSH_ACCESS=external` (when the operator installs keys) or grant
`SSHKeysReadOnly`. This change is also recorded in
[Migrating to 0.2.0](migration-0.2.0.md#ssh-access-gate-and-identity-checks).

### Identity file checks

When `ssh_identity_file` is configured, both `mriya run` and `mriya init`
expand a leading `~/` through `HOME` and check that the file exists and is
readable before the gate, `preflight`, or any create request. A missing or
unreadable file fails with a message naming the expanded path and suggesting
`MRIYA_SYNC_SSH_ACCESS=ephemeral` or a readable `ssh_identity_file`. A path
that is not a regular file, such as a directory, is refused the same way.

In `ephemeral` mode the generated key path replaces `ssh_identity_file` for
that invocation only; the loaded configuration is not rewritten.

### Ephemeral user-data composition

In `ephemeral` mode, Mriya installs the generated public key with a POSIX shell
script rendered for `root` and, when `ssh_user` differs, for the configured
user as well. The script resolves each home directory with `getent passwd`,
creates `.ssh` with mode `700`, appends the key only if absent, sets
`authorized_keys` to mode `600`, changes its owner, and exits non-zero with a
message when an account is missing.

The script is delivered through the instance's `cloud-init` user-data before
power-on:

- With no configured user-data, Mriya sends the script alone. This is the
  single-part form the live probe verified.
- With a single-part user-data payload whose first line is a complete
  `#!`, `#cloud-config`, `#cloud-boothook`, or `#include` header, Mriya
  combines the script and the payload in a `multipart/mixed` document. The
  key-installation script is the first part and its filename sorts before the
  user part.
- A payload that is already a MIME document, starts with another header such
  as `#cloud-config-archive` or `#cloud-config-jsonp`, or starts with anything
  else, is refused before allocation; the header must be the whole first line,
  not a prefix of a longer one. The guidance states that a manually maintained
  multipart document needs the key-installation script installed as its first
  part, `MRIYA_SYNC_SSH_ACCESS=external`, and a matching local
  `ssh_identity_file`; Mriya does not guess at nested MIME structure or
  cloud-init archive formats. Each accepted header is labelled with the MIME
  type cloud-init routes to its handler: `text/x-shellscript`,
  `text/cloud-config`, `text/cloud-boothook`, or `text/x-include-url`.

The composed payload also triggers the existing cloud-init wait, so the remote
command starts only after cloud-init reports completion.

For `mriya init`, the formatter helper receives Mriya's key-installation script
alone in a Mriya-owned helper payload. Caller cloud-init user-data is still
cleared from the helper request and is never forwarded to the formatter;
preflight sees the caller's original request unchanged. `mriya init` still has
the independent `b_ssd` volume-creation blocker recorded in
[issue #153](https://github.com/leynos/mriya/issues/153); the SSH route works
for the helper only when that path is reachable.

The generated private key lives in a private temporary directory that resolves
outside the synced workspace, even when `TMPDIR` points inside the workspace
directly or through a symbolic link; Mriya falls back to `/tmp` or `/var/tmp`
and refuses preparation when no candidate lies outside. On Unix the directory
has mode `700` and the key file mode `600`; on Windows both receive a protected
access control list granting only the current account, applied with `icacls`,
and key generation fails if that restriction cannot be applied. It is removed
on normal completion, error returns, and unwinding through `Drop`; an explicit
close reports a removal failure as a warning after the workflow result is
reported. Cleanup does not run when the process is killed abruptly, for example
by `SIGKILL`, or terminated without unwinding. A warning means the directory
could not be removed; delete it by hand.

### IAM permissions

The following permission sets are sufficient for the workflows described in
this guide. The mapping from endpoints to permission sets is derived from
Scaleway's permission-set descriptions, not tested operation by operation; the
operator should confirm it against the account and current provider
documentation.

| Workflow and endpoint                                                                                                                | Permission set                                                                                                                                                           |
| ------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Create, power on, and delete instances; upload user-data through `PATCH /instance/v1/zones/{zone}/servers/{id}/user_data/cloud-init` | `InstancesServerCreate`, `InstancesServerWrite`, `InstancesServerStart`, `InstancesServerDelete`, `InstancesServerRead`, `InstancesServerList`, or `InstancesFullAccess` |
| Resolve the image metadata during preflight (`GET /instance/v1/zones/{zone}/images`)                                                 | `InstancesImageRead`, or `InstancesFullAccess`                                                                                                                           |
| Create, attach, detach, and delete cache volumes                                                                                     | `BlockStorageFullAccess`                                                                                                                                                 |
| List project SSH keys for the default `project-key` gate (`GET /iam/v1alpha1/ssh-keys`)                                              | `SSHKeysReadOnly`                                                                                                                                                        |
| Register a project SSH key in the Scaleway console or with the Scaleway CLI                                                          | `SSHKeysFullAccess`                                                                                                                                                      |

_Table 1: Scaleway IAM permission sets needed by Mriya workflows._

`SSHKeysFullAccess` is needed only to register a project key. Mriya itself
never creates, lists-and-modifies, or deletes project keys, and the `ephemeral`
and `external` routes need no IAM SSH-key permission at all.

### Find `SCW_DEFAULT_PROJECT_ID` with a restricted key

A restricted API key may not be allowed to list projects through IAM; that
listing requires `ProjectReadOnly`. Alternatives that do not need it:

- Copy the project ID from **Project Settings** in the Scaleway console.
- Read `project_id` from any instance or volume that the key is allowed to
  read, for example the instance or volume detail response.

Set the value as `SCW_DEFAULT_PROJECT_ID` or the root-level
`default_project_id` key in `mriya.toml`.

### Choosing the SSH user

On the Ubuntu cloud images Mriya resolves, both `root` and `ubuntu` exist. Keep
`ssh_user = root` with the default `remote_path` of `/home/ubuntu/project`: the
directory exists, and `root` avoids the cache ownership problems described under
[Persistent cache volume](#persistent-cache-volume). The example `mriya.toml`
above uses `root` for this reason.

If `ssh_user = ubuntu`, either grant `ubuntu` write access to the cache mount
point and each cache subdirectory, or set `MRIYA_SYNC_ROUTE_BUILD_CACHES=false`
and place caches manually. The ephemeral key script installs the key for
`ubuntu` as well as `root`, so login works for either account.

### Routes that are not recommended

Top-level `ssh_authorized_keys` in a `#cloud-config` payload did not authorize
`root` during the live probe on 7 November 2026, even with
`disable_root: false`, for a cause that was not established. Mriya therefore
uses the shell-script route instead.

Scaleway's `scw-fetch-ssh-keys` also documents an `AUTHORIZED_KEY=` server tag
route for `root`. Mriya does not use that route and it is untested here.

### Key-installation script example

The following example shows the exact script Mriya renders for `root` and a
placeholder public key. The placeholder is not a real key. The script is
verified locally against the renderer and POSIX shell syntax; live verification
on a Scaleway instance is pending. In `ephemeral` mode Mriya generates this
script automatically from the ephemeral public key.

<!-- tested-example: ssh-key-script-example -->

```sh
#!/bin/sh
set -eu
if ! getent passwd root >/dev/null 2>&1; then
  echo "mriya: user root does not exist on this instance" >&2
  exit 1
fi
home=$(getent passwd root | cut -d: -f6)
if [ -z "$home" ]; then
  echo "mriya: user root has no home directory" >&2
  exit 1
fi
ssh_dir="$home/.ssh"
authorized_keys="$ssh_dir/authorized_keys"
mkdir -p "$ssh_dir"
chmod 700 "$ssh_dir"
touch "$authorized_keys"
if ! grep -qxF 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyMaterial mriya-ephemeral-1234' "$authorized_keys"; then
  if [ -s "$authorized_keys" ] && [ -n "$(tail -c 1 "$authorized_keys")" ]; then
    printf '\n' >> "$authorized_keys"
  fi
  printf '%s\n' 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyMaterial mriya-ephemeral-1234' >> "$authorized_keys"
else
  echo "mriya: mriya ephemeral key already installed"
fi
chmod 600 "$authorized_keys"
chown -R root "$ssh_dir"
```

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
build outputs _across_ runs also needs the cache volume, because each run uses
a fresh VM. The `.git` directory is excluded from transfer.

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

<!-- tested-example: users-run-instance-override -->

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

<!-- tested-example: users-boot-volume-config -->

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
setting is a _different_ setting and still uses binary gibibytes (1024^3
bytes). Keep the two apart: the boot disk belongs to one instance and is not
retained across runs, while `default_volume_id` names a retained cache volume.
Instance teardown is ownership-aware after every run: the root volume the
create response reports is recorded as owned and its absence verified,
whichever storage family it belongs to. A later server listing never supplies
that ownership evidence: a different volume that later occupies slot `"0"` is
preserved rather than deleted. See
[Cleanup, recovery, and cancellation](#cleanup-recovery-and-cancellation).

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

<!-- tested-example: users-boot-volume-default-report -->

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

<!-- tested-example: users-boot-volume-range-refusal -->

```text
boot volume of 41000000000 bytes is outside the 20000000000..=40000000000
byte range instance type 'DEV1-S' accepts for l_ssd; set
SCW_BOOT_VOLUME_SIZE_GB inside that range
```

### What a run reports

After the instance exists and before readiness checks begin, both `mriya run`
and `mriya init` print two separate lines to standard error:

<!-- tested-example: users-allocation-report -->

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

Mriya can pass a cloud-init _user-data_ payload through to the provider when
creating the VM. The payload is uploaded after the server is created and before
the server is attached to a cache volume or powered on, so cloud-init applies
it on the very first boot. This allows installation of system packages or other
first-boot provisioning before the remote command starts.

Provide user-data either inline or via a local file:

<!-- tested-example: users-cloud-init-file -->

```bash
mriya run --cloud-init-file ./cloud-init.yml -- jq --version
```

Or inline (handy for short scripts):

<!-- tested-example: users-cloud-init-inline -->

```bash
mriya run --cloud-init "#!/bin/sh\necho ready" -- sh -lc 'echo ok'
```

A file path starting with `~/` is expanded through `HOME` before the file is
read:

<!-- tested-example: users-cloud-init-tilde -->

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
- `MRIYA_SYNC_SSH_ACCESS` — SSH access mode: `project-key` (default),
  `ephemeral`, or `external`; see [SSH access](#ssh-access).
- `MRIYA_SYNC_SSH_IDENTITIES_ONLY` — set to `true` to add
  `-o IdentitiesOnly=yes` to every SSH and rsync call (default: `false`;
  `ephemeral` always enables it).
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
is a transport failure: the run fails and Mriya runs ownership-aware cleanup,
which detaches preserved and retained volumes before deleting owned resources.
If that cleanup cannot verify its postconditions, the error names the resources
that may remain and the journal `mriya recover` replays, because a failed
delete can leave a billable resource behind. Syncing over a connection that has
already broken would only produce a later, less informative error.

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
> The attachment payload now declares `volume_type` for an SBS cache entry,
> derived from the server's root volume: the provider accepts only volumes from
> the server's own storage family. A create that fails after the cache may be
> attached records the cache as retained and leaves the server in place until
> cleanup can detach it, so an ambiguous failure no longer risks the volume.
> Read
> [Cleanup, recovery, and cancellation](#cleanup-recovery-and-cancellation)
> before relying on a volume for data you cannot recreate.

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
rather than treated as unset. Cleanup is ownership-aware, and the volume's
disposition decides what happens to it:

- A failure before formatting starts leaves the new volume **owned**, so
  verified cleanup deletes it. Nothing is preserved that the run did not finish
  preparing.
- A failure after formatting starts may leave a filesystem on the volume, so
  the run marks it format-pending and cleanup promotes it to **retained**,
  detaches it, and preserves it. That retains a billable volume even though
  preparation did not complete; remove it manually if it is no longer needed.
- A formatted volume is marked **retained** before cleanup runs, so cleanup
  detaches it and preserves it. The helper instance is destroyed, but the
  formatted cache volume is kept.
- The configuration is written only after cleanup verifies its postconditions.
  If that write fails, the formatted volume is kept and the command prints the
  exact `default_volume_id` (or `SCW_DEFAULT_VOLUME_ID`) setting to add.

`mriya init` deletes a new volume only through ownership-aware cleanup, which
acts on what the ledger records as owned. When cleanup cannot confirm an
absence, the command reports the residual resource identifiers and the journal
path and exits with status 1; replay that journal with `mriya recover` once no
run owns the allocation, rather than looking for a bare volume. The
[recovery section](#the-recovery-journal-and-mriya-recover) has the command
reference. The tag-scoped janitor belongs to the live test suite: it deletes
each tagged server, then that server's implicit root volume (an SBS root
included), then the tagged volumes, and it does not sweep resources a run
created outside that test run; see
[Cleanup, recovery, and cancellation](#cleanup-recovery-and-cancellation).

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
where this does not arise, and the example configuration above sets `root` for
that reason; an operator who instead sets `ssh_user = "ubuntu"` can see a
cache-routed build fail with a permission error. Either keep the SSH user as
`root`, give the chosen user write access to the mount point **and** to each
cache subdirectory, or set `MRIYA_SYNC_ROUTE_BUILD_CACHES=false` and place
caches manually. Making only the mount point writable is not enough, because
the subdirectories are created separately and keep root ownership.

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
  [Cleanup, recovery, and cancellation](#cleanup-recovery-and-cancellation).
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
  presented, the number of attempts, and the last exit status and stderr. The
  error classifies the last probe as a publickey denial, a connection failure,
  or another failure, and gives guidance: check that the matching private key
  is available locally, set `MRIYA_SYNC_SSH_ACCESS=ephemeral`, or check
  `ssh_user`; a restricted API key cannot list or add project keys.
  `mriya init` runs the same gate before it formats the volume.
- Runs ownership-aware cleanup on every resolved exit. Before deleting a server
  it powers the guest off and detaches every volume the ledger records as
  retained or borrowed, because the provider deletes attached volumes with the
  server; a volume it cannot detach is reported as residual and the server is
  kept. It then deletes the server, the volumes the run owns, and the routed
  public address, and confirms each absence with an identity-checked listing. A
  retained cache volume is confirmed present and detached rather than deleted.
  The verification covers servers, both volume families, and public addresses;
  see
  [Cleanup, recovery, and cancellation](#cleanup-recovery-and-cancellation). A
  cancelled future, a panic, or a process signal can end the scope before
  cleanup runs; the journal then lets `mriya recover` reconcile the run.

Every Scaleway API request — including product-catalogue and image lookup,
instance reads and lists, server or volume creation, cloud-init user-data
upload, power-on, volume attach or detach, and deletion — has a 30-second
timeout. That includes the instance read `mriya init` performs before it
detaches the volume, so a hung provider cannot leave the command waiting
indefinitely. If a request times out, Mriya reports a provider error; check
connectivity to the Scaleway API and the instance's actual state before
retrying, as the request may have reached Scaleway even though its response did
not arrive. A cache-volume create whose request times out is instead treated as
an ambiguous allocation: the pending marker stays in the journal and the volume
is reconciled by allocation tag, so cleanup or a later recovery either finds it
or keeps the journal. A rejected provider response includes the HTTP status and
the response body when it is readable, or an explicit unreadable-body detail
when it is not. A server or cache-volume create that receives a 3xx or 5xx
response, or a body that cannot be read, is reconciled by the run's allocation
tag before it is reported as an unknown outcome.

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
not on the Make target. Unless that variable is `1`, `true`, or `yes`, the
three live test binaries skip every scenario, so an unconfigured run provisions
nothing. Setting the variable in a bare `cargo test` also creates real,
billable resources, but only `make scaleway-test` generates a test-run ID and
runs the janitor sweep around the tests.

Other tests in the suite do use the network stack, but only against loopback
servers and local files: the Scaleway request tests point the backend at a stub
HTTP server on the loopback interface, and the sync tests copy files locally.
No test contacts a cloud provider unless the live suite is enabled.

<!-- tested-example: users-scaleway-test -->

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

The janitor sweeps the resources tagged for the current test run, together with
each tagged server's implicit root volume, which carries no tag of its own. It
deletes tagged servers with `with-volumes=none`, then removes the recorded root
volume of each tagged server, then deletes the tagged Block Storage volumes.
Because a root is untagged, the sweep records it from the server listing and
deletes it through the API family that owns it: Block Storage for an SBS root,
the Instances API for a local one. The sweep re-lists the tagged servers and
volumes and checks the recorded roots to confirm it is clean; IP addresses are
not listed or checked.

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
server deletion and remaining billable. Ownership-aware cleanup now records
that root as owned, deletes it through the Block Storage API, and verifies its
absence; see
[Cleanup, recovery, and cancellation](#cleanup-recovery-and-cancellation).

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

Two behaviours affect that lifetime unexpectedly:

- `mriya init` deletes the volume it created only when formatting had not
  started: a failure before formatting starts leaves it owned, and verified
  cleanup removes it. Once formatting has started, the volume is marked
  retained, detached, and kept, and its ID is written to configuration only
  after cleanup succeeds. A failed configuration write keeps the formatted
  volume and prints the setting to add. A format that started but whose outcome
  is uncertain is retained too: the format-pending marker makes the next
  attempt or recovery preserve the volume, so an incomplete preparation can
  still leave a billable volume behind.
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

### Cleanup, recovery, and cancellation

Each `mriya run` and `mriya init` records every allocation it makes in an
ownership ledger, and persists that ledger to a journal before the provider can
create anything. Cleanup works from the ledger rather than from one server
handle, and it verifies the state it leaves behind. The guarantee covers
resolved outcomes only: a future cancelled at an await, a panic, or a process
signal can end the scope before cleanup runs, and a provider that deletes a
resource for its own reasons is not observable here. A teardown that resolves
successfully is only as strong as the backend's contract that the provider
confirmed the resource is gone.

- **Owned** resources — the server, the root volume its create response
  reported, a cache volume `init` created, and every public address the create
  response reports in either its singular or list field — are deleted through
  the API that owns each one. Each absence is confirmed by a successful,
  identity-checked listing; a 404 answered to a delete is evidence, not proof,
  so the listing decides. A public address is released only when the provider
  reports it dynamic and the journal does not record it static; a static report
  is retained as residual without a delete request, because its ownership is
  not proven. A volume later found in slot `"0"` without matching create-time
  evidence is borrowed: it is detached and preserved, not deleted.
- **Retained** volumes — the cache volume when `run` uses one, and the new
  volume after `init` has formatted it — are confirmed present and detached.
  They are never deleted by cleanup.
- **Borrowed** resources, such as the image and any volume attached outside
  Mriya, are never deleted. A borrowed volume is detached before the server is
  deleted.

Before deleting a server, cleanup powers it off and detaches every volume the
ledger does not own, because the provider deletes attached volumes with the
server. A preserved volume that cannot be detached is reported as residual, and
the server is left in place rather than risking the data. A detach is verified
by reading the server again; a read-back naming another server, zone, or
project, carrying a blank attachment identifier, or still reporting the volume
keeps the server running, including on the failed-create path after a rejected
power-on. When an attach request times out or the provider answers with a 5xx
response, Mriya may not know whether the cache reached the server. The run
records that uncertainty in its journal; cleanup then refuses to delete the
server unless it observes the cache attached and verifies its detachment, so an
uncertain attachment cannot take the cache with the server. Repeated cleanup is
safe: a resource already confirmed absent counts as success. A resource found
in memory from a failed journal write is classified again and must be persisted
durably before the server can be deleted, so retrying cleanup cannot skip an IP
or volume record that the journal still lacks.

A confirmed absence is never an error. An authentication or authorization
denial always is: cleanup cannot prove the state, and reporting a leak as clean
would be worse than failing. If the create response names a root volume whose
storage family cannot be resolved, Mriya keeps that reported root identifier in
the journal and leaves the allocation unresolved, so cleanup and replay do not
settle while the root's removal is unverified. When a create response omits a
usable root volume, when an unreadable create response names a server without
create-time root evidence, or when tag reconciliation recovers a server without
a recorded root, Mriya records the server and the unproven-root marker together
in the journal and blocks server deletion in both cleanup and `mriya recover`,
so the server remains as the only route to the unrecorded root. Cleanup powers
that retained server off without deleting it and reports its identifier and
zone as residual. After an operator verifies the root or removes it,
`--resolve-unproven-root` (described under
[the recovery journal](#the-recovery-journal-and-mriya-recover)) records the
resolution so cleanup can delete the owned resources and settle the journal. An
unreadable create response recovers its public-address entries independently: a
well-formed entry or one with a usable identifier is recorded before rollback
so a surviving address can be released, while an entry with no usable
identifier keeps the server and leaves the allocation unresolved instead of
deleting the route to an address the journal cannot name. A reported address
whose allocation type cannot be verified is recorded as borrowed, never owned,
and sets the same guard; a decoded response with a missing, null, or blank
identifier or an absent type sets it through the ordinary decode path. When the
response reports the same identifier in both its list and legacy single field,
the reports are reconciled before ownership is assigned: an address is owned
only when every report proves it dynamic, so a missing or contradicting type
keeps it borrowed and unaccounted, and cleanup retains it rather than releasing
it on the strength of one field. Cleanup also retains an address listed as
unaccounted even when an older journal recorded the same identifier as owned,
and an older guard-only journal with no per-address entries retains every owned
address, because any of them could be the unaccounted one. An owned address the
provider reports static, or one an older journal recorded as static, is also
retained as residual without a delete request: an earlier build could keep one
report of a contradictory address and record it owned with no guard, and
journal version 1 cannot tell that writer from the current one. Check that
address in the provider console and remove it there if it is not yours, then
replay `mriya recover`; once the provider confirms it absent, cleanup settles.
Every unaccounted address is recorded in that snapshot, and the guard clears
only after each one is resolved; an address whose ownership remains unproven
stays borrowed, even if a later server read reports it as dynamic. Resolving
one guard clears the shared unknown-outcome flag only when no other guard
remains. A malformed address field, or a journal whose guard predates
per-address entries, leaves the number of addresses unknown; that guard clears
only after the operator confirms removal. The guard is written into the journal
in the same snapshot as the server and reported root before any wait, so a
later read that omits the address, a failed-create rollback, or a replayed
journal cannot delete the server while an address remains unaccounted. Cleanup
powers that server off and reports it as residual. After an operator verifies
an owned dynamic address for each unaccounted entry, or confirms the
unaccounted addresses were removed, `--resolve-unaccounted-address` (described
under [the recovery journal](#the-recovery-journal-and-mriya-recover)) records
the resolution so recovery can release the addresses and settle the journal
once none remain. Cleanup runs on every resolved exit — success, a failed step,
and cancellation — and a failure is reported with the resource identifiers that
may remain, the remote command's status when one ran, and the journal path.

#### Configure a retained cache volume

`mriya init` records the volume it formatted in the configuration file, and a
run that attaches a configured volume records it as retained. Both use the same
root-level key:

<!-- tested-example: cache-volume-setting -->
```toml
default_volume_id = "11111111-2222-3333-4444-555555555555"
```

`SCW_DEFAULT_VOLUME_ID` overrides the file value for one run. The volume must
be in the instance's zone. If a formatted volume is no longer needed, delete it
in the provider console; Mriya will not delete a volume it recorded as retained.

#### The recovery journal and `mriya recover`

The journal lives under the Mriya state directory. `MRIYA_STATE_DIR` selects it
exactly; otherwise `XDG_STATE_HOME/mriya` is used when it is set, and
`~/.local/state/mriya` otherwise. Each file is written atomically, restricted
to the owner, and named after the run's allocation tag.

A run removes its journal only after cleanup verified every postcondition. A
journal therefore means an allocation may not have been settled — the process
was interrupted, the provider's answer to a create was lost, or cleanup could
not verify the state. Replay every journal with:

<!-- tested-example: recover-command -->
```bash
mriya recover
```

Recovery reclaims each journal whose owning process is gone, cleans up the
resources it names, and removes the journal only when cleanup verified its
postconditions. A journal whose process is still alive is skipped: that run
still owns the resources. A retained volume is preserved and reported with the
configuration setting that would make it reusable, so an interrupted `init`
keeps the cache it formatted.

A journal records no owning process on a host where `/proc` is unavailable, so
recovery cannot tell an interrupted allocation from a live one. Such a journal
is kept by default with a diagnostic naming it. Confirm that no `mriya run` or
`mriya init` owns the allocation, then replay it explicitly:

<!-- tested-example: recover-force -->

```bash
mriya recover --force
```

`--force` only affects journals whose owner could not be identified; a journal
whose recorded process is still alive is skipped regardless.

#### Resolving an unproven root

A journal whose create-time root could not be proven keeps its owned server
undeleted and powers it off. Resolve that guard only after checking the
provider's current state, by naming the journal's allocation tag and one of two
outcomes:

<!-- tested-example: resolve-unproven-root -->

```bash
mriya recover --resolve-unproven-root mriya-alloc-...=vol-root-id
mriya recover --resolve-unproven-root mriya-alloc-...=removed
```

`TAG=VOLUME_ID` records the volume the operator verified as the create-time
root. Recovery resolves that identifier through both volume APIs, records a
surviving root as owned for deletion, and accepts a root confirmed absent
without guessing its storage family. `TAG=removed` confirms that the unproven
root was removed; recovery records no replacement identifier and continues to
treat every unrecorded attachment as borrowed, detaching and preserving a
volume in slot `"0"` before deleting the server. Neither form infers ownership
from the server's current attachment map. Resolving this guard clears the
shared unknown-outcome flag only when no unaccounted-address guard remains.
Repeat `--resolve-unproven-root` for additional journals; more than one value
for the same tag is rejected.

#### Resolving an unaccounted public address

A journal whose create response reported a public address without a usable
identifier, or whose allocation type could not be verified, keeps its owned
server undeleted and powers it off. Resolve that guard only after checking the
provider's current state, by naming the journal's allocation tag and one of two
outcomes:

<!-- tested-example: resolve-unaccounted-address -->

```bash
mriya recover --resolve-unaccounted-address mriya-alloc-...=ip-orphan-id
mriya recover --resolve-unaccounted-address mriya-alloc-...=ip-second-id
mriya recover --resolve-unaccounted-address mriya-alloc-...=removed
```

`TAG=IP_ID` records the address the operator verified as owned and dynamic, so
recovery records it as an owned address for cleanup to release while the server
is deleted. Cleanup still retains a present address that the provider reports
static, or that the journal records as static, because that report does not
prove ownership; remove such an address in the provider console and confirm the
outcome with `TAG=removed`. A create response can report more than one
unaccounted address, so repeat `TAG=IP_ID` once per recorded address for the
same tag. The guard clears only after the last entry is resolved, and any entry
still unresolved stays borrowed. Resolving the last entry clears the shared
unknown-outcome flag only when no unproven-root marker remains. `TAG=IP_ID`
cannot resolve a journal whose number of unaccounted addresses is unknown, such
as one written before per-address entries were recorded or one whose create
response carried a malformed address field; confirm the outcome with
`TAG=removed` instead. `TAG=removed` confirms that all the unaccounted
addresses for that tag and their server were removed; recovery records no
replacement identifier and releases only the addresses the journal already
recorded. Neither form infers ownership from the server's current attachment
map. Repeat `--resolve-unaccounted-address` for additional journals; a
`TAG=removed` value cannot be combined with another value for the same tag, and
cannot be repeated for that tag.

Current recoveries keep their exclusive claim at `.<journal>.claim` and publish
a migration fence at the older `.<journal>.lock` path. The fence is valid JSON
with no owner, so an older build leaves it alone instead of displacing the
current claim. Any other file at the legacy path — including one recording an
exited owner — is refused with the claim path named; an older reclaimer may
already have read that owner and paused before replacing the file.

Before granting a claim, a current recovery also migrates an abandoned
version-1 journal to schema version 2. It replaces the journal's logical path
with a migration barrier directory and writes the migrated record to
`record.json` inside it. The replacement uses an atomic exchange where the
platform supports one; otherwise it renames the old file aside, moves the
barrier into place, and removes the old file. An older build opens the journal
path as a regular file, so it cannot read a barrier directory, and its atomic
restore rename fails against a directory. An older recovery that already loaded
the version-1 record therefore cannot rewrite the journal or start cleanup
beside the new claim. Older journal listings also skip directories, so a later
older recovery does not discover the barrier.

On a host without atomic exchange, fallback publication renames the old file
aside before moving the barrier into place. If recovery is interrupted between
those steps, the logical path is absent, with a hidden backup file and a hidden
staging directory left beside it. A later journal listing reports the logical
journal again, and the next `mriya recover` promotes the staged barrier or
restores the backup before replaying, so the journal's recorded resources are
not hidden. Once a barrier or original journal is in place, any leftover backup
or staging directory is obsolete: recovery renames it to a hidden retired name
that listings and repair ignore, then removes it. Settlement retires these
artefacts before removing the logical journal, so a failed deletion cannot
leave an old record that a later recovery would restore and replay.

An older recovery that had already begun cleanup before the barrier was
published cannot be stopped by that barrier. Before running a current recovery
on a host that may still have an older build, confirm that no older
`mriya recover` process is running for the journals. Stop any older recovery
and wait for it to exit before starting the current one; treat an older
recovery that was paused or resumed from a stale read as running until it
exits. On a platform or filesystem without atomic exchange, keep older
recoveries stopped for the whole migration. An older reclaimer that paused
before the fence was published can still rename or remove the fence when it
resumes; replay verifies the fence before starting cleanup and reports a
missing or replaced fence, so treat that report as a reason to confirm no older
recovery is running before retrying.

Confirm that no older recovery is running, remove a refused legacy claim file,
and retry. A claim whose body is empty or malformed, or cannot be read, is
likewise never reclaimed by age: its writer may still be starting or an older
recovery may still be using it. Recovery stops and names the claim file;
confirm that no recovery is running for that journal, remove that claim file,
and retry.

#### Cancellation

`SIGINT` (Ctrl+C) and `SIGTERM` cancel the run. Mriya stops the SSH children it
started, runs the same ownership-aware cleanup, and exits with the conventional
signal status — 130 for `SIGINT`, 143 for `SIGTERM` — when cleanup completed. A
second signal stops cleanup early and leaves the journal for `mriya recover`;
the exit status is then 1 because the resources may remain.

#### Limits of the verification

The guarantees above are established by the deterministic suite against a
loopback provider API and recorded HTTP stubs. They are not a live-account
attestation: no recorded live run has exercised the full inventory before and
after a teardown. The opt-in live inventory scenarios compare server, volume,
and address listings around a run, including around the cache lifecycle, but
they require credentials and have not been recorded as executed in this
repository. Treat them as the check to run before relying on cleanup for an
account with resources you care about.

The janitor used by the live test suite remains tag-scoped to one test run and
does not cover resources created outside it.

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

<!-- tested-example: users-scaleway-boot-test -->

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

<!-- tested-example: users-scaleway-boot-summary -->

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

<!-- tested-example: users-build-path -->

```bash
export PATH="${BUILD_TOOLS_PREFIX:-$HOME/.local}/bin:$PATH"
```

A release build (`make release`) needs neither `mold` nor the preflight. It
assigns its own `RUSTFLAGS`, which displaces the configuration's flags, so a
shipped artefact keeps the platform linker. To build with the platform linker
directly, assign an empty `RUSTFLAGS`:

<!-- tested-example: users-release-platform-linker -->

```bash
RUSTFLAGS="" cargo build --release
```

## Using Mriya as a library

The crate exposes the same behaviour the binary uses, so a program can expand a
`~/` path or resolve cloud-init user-data without going through the CLI. Every
entry point that reads the environment has two forms: the default one reads the
real process environment, and a `_with_env` counterpart takes any
`mockable::Env` so your own tests can inject a value.

<!-- tested-example: users-library-tilde -->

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
