Feature: Artefact collection during a remote run

  Scenario: Collect artefacts before teardown when the workload exits non-zero
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "7"
    And artefact collection is configured for "results"
    And the collection digest setup fails
    And the collection transfer fails with status "23"
    When I orchestrate a remote run for "cargo test"
    Then the run result exit code is "7"
    And collection ran before the instance was destroyed
    And the collection report records "results" as "failed"

  Scenario: Collect artefacts after the workload runner fails
    Given a ready backend and sync pipeline
    And the rsync step succeeds
    And the remote command cannot be started
    And artefact collection is configured for "results"
    And the collection digest setup fails
    And the collection transfer succeeds
    When I orchestrate a remote run for "cargo test"
    Then the run error is a remote failure
    And collection ran before the instance was destroyed
    And the collection report records "results" as "unverified"

  Scenario: Keep the workload status when artefact collection fails
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "0"
    And artefact collection is configured for "results"
    And the collection digest setup fails
    And the collection transfer fails with status "23"
    When I orchestrate a remote run for "echo ok"
    Then the run result exit code is "0"
    And collection ran before the instance was destroyed
    And the collection report records "results" as "failed"

  Scenario: Do not collect artefacts when workspace sync fails
    Given a ready backend and sync pipeline
    And sync fails with status "12"
    And artefact collection is configured for "results"
    When I orchestrate a remote run for "cargo test"
    Then the run error mentions sync failure
    And the instance is destroyed exactly once
    And collection did not run

  Scenario: Report an empty collection before teardown when no paths are declared
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "0"
    And artefact collection is configured with no paths
    When I orchestrate a remote run for "echo ok"
    Then the run result exit code is "0"
    And collection ran before the instance was destroyed
    And the collection report has no paths

  Scenario: Leave the invocation sequence unchanged when collection is not configured
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "echo ok"
    Then the run result exit code is "0"
    And the instance is destroyed exactly once
    And the runner recorded only the readiness probe, workspace sync and remote command
