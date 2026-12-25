Feature: Paired comparison on one VM

  Scenario: Run five alternating pairs on one instance
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    When I run a five-pair comparison for "echo ok"
    Then one instance was created and one destroyed
    And each arm was synced into its own directory
    And the workload order alternates A/B then B/A
    And the manifest records every invocation with round, arm and position
    And each arm workload exports its staged source facts
    And the comparison exit code is "0"

  Scenario: Stop on the first failing invocation
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    And the comparison runner fails workload "3" with exit code "7"
    When I run a five-pair comparison for "echo ok"
    Then the comparison exit code is "7"
    And the comparison stopped after "3" workload invocations
    And the manifest status is "command-failed"
    And one instance was created and one destroyed

  Scenario: Report a teardown failure
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    And the comparison backend fails during teardown
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the manifest status is "failed"
    And teardown is recorded as failed

  Scenario: Report a workload failure and a teardown failure together
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    And the comparison runner fails workload "3" with exit code "7"
    And the comparison backend fails during teardown
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the manifest status is "command-failed"
    And teardown is recorded as failed

  Scenario: Cancel before provisioning
    Given a comparison backend and two staged working-tree arms
    And the comparison is cancelled before provisioning
    When I run a five-pair comparison for "echo ok"
    Then no instance was created or destroyed
    And the manifest status is "interrupted"

  Scenario: Cancel during preparation
    Given a comparison backend and two staged working-tree arms
    And the comparison is cancelled during preparation
    When I run a five-pair comparison for "echo ok"
    Then one instance was created and one destroyed
    And no arm was transferred
    And the manifest status is "interrupted"

  Scenario: Fail during creation
    Given a comparison backend and two staged working-tree arms
    And the comparison backend fails during creation
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the manifest status is "failed"

  Scenario: Fail during readiness
    Given a comparison backend and two staged working-tree arms
    And the comparison backend fails during readiness
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the manifest status is "failed"
    And one instance was created and one destroyed

  Scenario: Fail during an arm transfer
    Given a comparison backend and two staged working-tree arms
    And the comparison transfer fails
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the manifest status is "failed"
    And no workload invocation ran
    And one instance was created and one destroyed

  Scenario: Cancel between invocations
    Given a comparison backend and two staged working-tree arms
    And the comparison is cancelled after "3" invocations
    When I run a five-pair comparison for "echo ok"
    Then one instance was created and one destroyed
    And the comparison stopped after "3" workload invocations
    And the manifest status is "interrupted"

  Scenario: Expire before provisioning
    Given a comparison backend and two staged working-tree arms
    And the comparison request expires before provisioning
    When I run a five-pair comparison for "echo ok"
    Then the comparison exit code is "1"
    And the manifest status is "expired"
    And no instance was created or destroyed

  Scenario: Fail the deadline wrapper during an invocation
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    And the comparison request has a future deadline
    And the comparison runner fails the wrapper at invocation "1"
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the comparison error mentions "the guest deadline wrapper could not run the workload"
    And the manifest status is "failed"
    And the comparison stopped after "1" workload invocations
    And one instance was created and one destroyed

  Scenario: Expire the deadline wrapper during an invocation
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    And the comparison request has a future deadline
    And the comparison runner expires the wrapper at invocation "1"
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the manifest status is "expired"
    And the comparison stopped after "1" workload invocations
    And one instance was created and one destroyed

  Scenario: Route build caches per arm
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    And build caches are routed per arm
    When I run a five-pair comparison for "echo ok"
    Then one instance was created and one destroyed
    And the arm target directories were prepared
    And each arm exports its own build target directory
    And the comparison exit code is "0"

  Scenario: Do not prepare arm targets when routing is disabled
    Given a comparison backend and two staged working-tree arms
    And the comparison runner records every invocation
    When I run a five-pair comparison for "echo ok"
    Then one instance was created and one destroyed
    And no arm target preparation command ran
    And the comparison exit code is "0"

  Scenario: Expire at the request expiry on the injected clock
    Given a comparison backend and two staged working-tree arms
    And the comparison request expires at the injected clock
    When I run a five-pair comparison for "echo ok"
    Then the comparison exit code is "1"
    And the manifest status is "expired"
    And no instance was created or destroyed

  Scenario: Fail closed when the comparison clock cannot be read
    Given a comparison backend and two staged working-tree arms
    And the comparison request has a future deadline
    And the comparison clock cannot be read
    When I run a five-pair comparison for "echo ok"
    Then the comparison failed
    And the comparison error mentions "clock unreadable"
    And the manifest status is "failed"
    And no instance was created or destroyed
