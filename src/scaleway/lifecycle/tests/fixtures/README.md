# SBS-rooted response fixtures

`create-server-sbs-recorded.json` and `list-instance-sbs-recorded.json` model
the Scaleway Instances API v1 responses for an SBS-rooted `DEV1-S` server. They
exist to keep the parser honest about the shape the provider returns: the root
volume entry has no `name`, reports `size: null`, and carries fields this
client does not read.

> [!IMPORTANT]
> These are **reconstructed**, not captured, fixtures. No Scaleway credentials
> were available where they were written, so live capture is outstanding. The
> `-recorded` suffix names the shape they model, not their provenance. With
> [#176](https://github.com/leynos/mriya/issues/176) landed, credentials are
> now the only blocker for the capture procedure below; issue
> [#177](https://github.com/leynos/mriya/issues/177) keeps the live-capture
> criterion open until it is run.

## Intended capture

| Field          | Value                                         |
| -------------- | --------------------------------------------- |
| Capture date   | 30 November 2026                              |
| Zone           | `fr-par-1`                                    |
| Instance type  | `DEV1-S`                                      |
| Image label    | `Ubuntu 24.04 Noble Numbat` (`x86_64`)        |
| Mriya commit   | `c58f45e`                                     |
| Create request | `POST /instance/v1/zones/fr-par-1/servers`    |
| List request   | `GET /instance/v1/zones/fr-par-1/servers?...` |

The create body is the one `create_instance_stopped` builds, with `stopped` and
`cloud_init` omitted because the provider rejects them
([#176](https://github.com/leynos/mriya/issues/176)):

```json
{
  "name": "mriya-recorded",
  "commercial_type": "DEV1-S",
  "image": "img-recorded",
  "project": "project-placeholder",
  "routed_ip_enabled": true,
  "dynamic_ip_required": true,
  "tags": ["mriya", "ephemeral", "mriya-test-run-recorded"],
  "volumes": {
    "0": {"volume_type": "sbs_volume", "size": 20000000000, "boot": true}
  }
}
```

## Capture status

**These fixtures were not captured live for this revision.** The development
environment used to prepare them had no `SCW_SECRET_KEY` or
`SCW_DEFAULT_PROJECT_ID`, and no Scaleway CLI configuration, so no
authenticated request could be made. They reproduce the v1 response shape from
two sources:

- the [Instance API v1 OpenAPI
  schema](https://www.scaleway.com/en/developers/api/instance/v1/schema.yml),
  which types `VolumeServer.name` and `VolumeServer.size` as nullable;
- the live failure recorded in [issue
  #177](https://github.com/leynos/mriya/issues/177), where the create response
  for an SBS root failed with `missing field name` because the volume entry
  omitted it.

The list fixture represents the response after the server was powered on, so
its state is `running` and its permitted action is `poweroff`. Refresh both
files with a credentialed run of the request above, then keep every key,
nesting, null and absent key exactly as the provider returned it.

## Sanitization

Identifiers, addresses, hostnames and tokens are replaced with fixed
placeholders. The replacements preserve the JSON types and lengths needed by
the parser:

- server, volume, image, snapshot, IP, security-group and bootscript
  identifiers use readable `*-recorded` placeholders;
- project and organization identifiers use `project-placeholder` and
  `organization-placeholder`;
- the public address is `192.0.2.10` from the TEST-NET-1 documentation range;
- the MAC address is the locally administered `02:00:00:00:00:01`;
- timestamps use the provider's RFC 3339 format with fixed values.

The SBS root volume deliberately keeps its missing `name` and its `size: null`.
Those two facts are the regression this fixture exists to catch; do not add a
`name` when refreshing it.
