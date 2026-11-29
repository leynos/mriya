# rstest-bdd link compatibility

The three `rstest-bdd` documents imported at tag `v0.6.0` are byte-identical to
upstream; see [`rstest-bdd-doc-provenance.md`](rstest-bdd-doc-provenance.md).
Their relative links name upstream documents that this repository does not
carry, and editing the imports to repoint them would break the recorded SHA-256
values. This page is the compatibility route for those links, kept outside the
imports.

Anchors resolve inside the imported file that carries the link. Upstream
targets are pinned to the same tag the text came from, so a reader reaches the
exact revision the import describes.

| Link target in the imported text                                | Destination                                                                                                                                                                                  |
| --------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `v0-6-0-migration-guide.md` and `#migrate-a-stateful-gpui-test` | [`rstest-bdd-v0-6-0-migration-guide.md`](rstest-bdd-v0-6-0-migration-guide.md#migrate-a-stateful-gpui-test), or the forwarding page [`v0-6-0-migration-guide.md`](v0-6-0-migration-guide.md) |
| `adr-006-fallible-scenario-functions.md`                        | <https://github.com/leynos/rstest-bdd/blob/v0.6.0/docs/adr-006-fallible-scenario-functions.md>                                                                                               |
| `adr-007-harness-context-injection.md`                          | <https://github.com/leynos/rstest-bdd/blob/v0.6.0/docs/adr-007-harness-context-injection.md>                                                                                                 |
| `adr-009-consistent-implicit-fixture-name-normalization.md`     | <https://github.com/leynos/rstest-bdd/blob/v0.6.0/docs/adr-009-consistent-implicit-fixture-name-normalization.md>                                                                            |
| `adr-012-guard-based-stepcontext-borrowing.md`                  | <https://github.com/leynos/rstest-bdd/blob/v0.6.0/docs/adr-012-guard-based-stepcontext-borrowing.md>                                                                                         |
| `rstest-bdd-design.md`, with section anchors                    | <https://github.com/leynos/rstest-bdd/blob/v0.6.0/docs/rstest-bdd-design.md>                                                                                                                 |
| `developers-guide.md`                                           | [`developers-guide.md`](developers-guide.md#bdd-testing-with-rstest-bdd), Mriya's own guide, which is a different document                                                                   |

Two boundaries are worth stating next to these links:

- **Version boundary.** The tag `v0.6.0` text mentions interfaces 0.6.0 does
  not provide (`HarnessResult`, `RustStepIndexResult`) and material from the
  separate `rstest-bdd-harness-gpui` crate (the stateful GPUI playbook and its
  "published GPUI 0.2.2 stateful step variants"). Mriya adopts nothing beyond
  0.6.0 and uses no GPUI harness. Guard-based `StepContext` borrowing
  (`try_borrow`, `try_borrow_mut`, `FixtureRef`, `FixtureRefMut`, and
  concurrent mutable guards for distinct fixtures) exists in 0.6.0 but is
  unused here. [`rstest-bdd-doc-provenance.md`](rstest-bdd-doc-provenance.md)
  records the same boundary.
- **Truncated example.** The "Debugging data table errors" section ends with an
  import-only snippet upstream; the example body is missing from the imported
  text. [`developers-guide.md`](developers-guide.md#bdd-testing-with-rstest-bdd)
  carries a corrected, repository-authored example.
