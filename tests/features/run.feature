Feature: Remote execution via mriya run

  Scenario: Propagate remote exit codes through the CLI orchestrator
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "7"
    When I orchestrate a remote run for "cargo test"
    Then the run result exit code is "7"
    And the instance is destroyed exactly once

  Scenario: Surface sync failures and still teardown
    Given a ready backend and sync pipeline
    And sync fails with status "12"
    When I orchestrate a remote run for "cargo test"
    Then the run error mentions sync failure
    And the instance is destroyed exactly once

  Scenario: Surface teardown failure after success
    Given a backend that fails during teardown
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "echo ok"
    Then teardown failure is reported

  Scenario: Mount cache volume before syncing when volume ID is configured
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the run result exit code is "0"
    And the cache volume is mounted before files are synced
    And the instance is destroyed exactly once

  Scenario: Fail and tear down when the configured cache cannot be verified
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command fails
    When I orchestrate a remote run for "cargo build"
    Then the run error kind is "cache-mount"
    And the run stops before syncing when the cache cannot be verified
    And the instance is destroyed exactly once

  Scenario: Unmount and detach the cache before destroying the VM
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the run result exit code is "0"
    And the cache is unmounted before teardown
    And the teardown detaches the configured cache
    And the instance is destroyed exactly once

  Scenario: Report an unverified unmount after teardown succeeds
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    And the unmount command fails
    When I orchestrate a remote run for "cargo build"
    Then the run error kind is "unmount"
    And the instance is destroyed exactly once

  Scenario: Route Cargo caches to the mounted cache volume
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the remote command routes Cargo caches to the volume
    And the instance is destroyed exactly once

  Scenario: Allow disabling cache routing
    Given a ready backend and sync pipeline
    And cache routing is disabled
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the remote command does not route Cargo caches
    And the instance is destroyed exactly once

  Scenario: Wait for cloud-init readiness before executing the remote command
    Given a ready backend and sync pipeline
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init is already finished
    And the remote command returns exit code "0"
    When I orchestrate a remote run for "echo ok"
    Then cloud-init readiness is checked before executing the remote command
    And the run result exit code is "0"
    And the instance is destroyed exactly once

  Scenario: Surface cloud-init provisioning check failures and still teardown
    Given a ready backend and sync pipeline
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init check fails
    When I orchestrate a remote run for "echo ok"
    Then the run error mentions provisioning failure
    And the instance is destroyed exactly once

  Scenario: Surface cloud-init provisioning timeout and still teardown
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init provisioning times out
    When I orchestrate a remote run for "echo ok"
    Then the run error is a provisioning timeout
    And the run error includes a teardown failure note
    And the instance is destroyed exactly once

  Scenario: Create cache subdirectories after mounting the volume
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the mount command creates cache subdirectories
    And the instance is destroyed exactly once

  Scenario: Fail and tear down when cache directories cannot be created
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And cache directory creation fails
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the run error kind is "cache-mount"
    And the run error reports no unusable unmount
    And the cache unmount reports "unmounted"
    And the instance is destroyed exactly once

  Scenario: Fail when the directory failure is scripted after the exit code
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    And cache directory creation fails
    When I orchestrate a remote run for "cargo build"
    Then the run error kind is "cache-mount"
    And the run error reports no unusable unmount
    And the cache unmount reports "unmounted"
    And the instance is destroyed exactly once

  Scenario: Allow disabling cache directory creation
    Given a ready backend and sync pipeline
    And cache directory creation is disabled
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the mount command does not create cache subdirectories
    And the instance is destroyed exactly once

  Scenario: Wait for authentication after the SSH port becomes reachable
    Given a ready backend and sync pipeline
    And a readiness policy with a short retry interval
    And SSH authentication fails twice before it succeeds
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the run result exit code is "0"
    And the SSH invocations run two authentication probes before mounting
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure at the readiness deadline
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And a short SSH readiness policy
    And SSH authentication always fails
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH readiness failure
    And the run error names the configured user and identity
    And no files are synced and no remote command runs
    And no cache mount is attempted
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure and a failed teardown
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And a volume ID "vol-12345" is configured
    And a short SSH readiness policy
    And SSH authentication always fails
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH readiness failure
    And the run error includes a teardown failure note
    And the instance is destroyed exactly once

  Scenario: Surface a cache mount transport failure and tear down
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command fails over SSH with status "255"
    When I orchestrate a remote run for "cargo build"
    Then the run error is a cache mount failure
    And the run error names the mount destination
    And no files are synced and no remote command runs
    And the instance is destroyed exactly once

  Scenario: Surface a cache mount call without an exit status
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command terminates without an exit status
    When I orchestrate a remote run for "cargo build"
    Then the run error is a cache mount failure
    And no files are synced and no remote command runs
    And the instance is destroyed exactly once

  Scenario: Surface a cache mount that cannot start
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command cannot be started
    When I orchestrate a remote run for "cargo build"
    Then the run error is a cache mount failure
    And no files are synced and no remote command runs
    And the instance is destroyed exactly once

  Scenario: Surface a backend readiness failure and still teardown
    Given a ready backend and sync pipeline
    And the backend readiness wait fails
    When I orchestrate a remote run for "cargo test"
    Then the run error is a backend readiness failure
    And the instance is destroyed exactly once

  Scenario: Preserve the remote exit status when teardown fails
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And the scripted runner returns exit code "7"
    When I orchestrate a remote run for "cargo test"
    Then teardown failure is reported
    And the preserved remote exit code is "7"
    And the instance is destroyed exactly once

  Scenario: Report a missing remote status when teardown fails
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And the remote command terminates without an exit status
    When I orchestrate a remote run for "cargo test"
    Then teardown failure is reported
    And the teardown error reports a missing remote exit status
    And the instance is destroyed exactly once

  Scenario: Retain the instance when a sync failure is followed by a failed detach
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And cache detachment fails
    And sync fails with status "12"
    When I orchestrate a remote run for "cargo test"
    Then the run error mentions sync failure
    And the run error reports sync status "12"
    And the run error includes a teardown failure note
    And the run error reports that the instance was retained
    And the instance is retained
