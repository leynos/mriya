Feature: Remote execution via mriya run

  Scenario: Propagate remote exit codes through the CLI orchestrator
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "7"
    When I orchestrate a remote run for "cargo test"
    Then the run result exit code is "7"
    And the instance is destroyed

  Scenario: Surface sync failures and still teardown
    Given a ready backend and sync pipeline
    And sync fails with status "12"
    When I orchestrate a remote run for "cargo test"
    Then the run error mentions sync failure
    And the instance is destroyed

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
    And the instance is destroyed

  Scenario: Fail and tear down when the configured cache cannot be verified
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command fails
    When I orchestrate a remote run for "cargo build"
    Then the run error kind is "cache-mount"
    And the instance is destroyed

  Scenario: Unmount and detach the cache before destroying the VM
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the run result exit code is "0"
    And the cache is unmounted before teardown
    And the teardown detaches the configured cache
    And the instance is destroyed

  Scenario: Report an unverified unmount after teardown succeeds
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    And the unmount command fails
    When I orchestrate a remote run for "cargo build"
    Then the run error kind is "unmount"
    And the instance is destroyed

  Scenario: Route Cargo caches to the mounted cache volume
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the remote command routes Cargo caches to the volume
    And the instance is destroyed

  Scenario: Allow disabling cache routing
    Given a ready backend and sync pipeline
    And cache routing is disabled
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the remote command does not route Cargo caches
    And the instance is destroyed

  Scenario: Wait for cloud-init readiness before executing the remote command
    Given a ready backend and sync pipeline
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init is already finished
    And the remote command returns exit code "0"
    When I orchestrate a remote run for "echo ok"
    Then cloud-init readiness is checked before executing the remote command
    And the run result exit code is "0"
    And the instance is destroyed

  Scenario: Surface cloud-init provisioning check failures and still teardown
    Given a ready backend and sync pipeline
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init check fails
    When I orchestrate a remote run for "echo ok"
    Then the run error mentions provisioning failure
    And the instance is destroyed

  Scenario: Surface cloud-init provisioning timeout and still teardown
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init provisioning times out
    When I orchestrate a remote run for "echo ok"
    Then the run error is a provisioning timeout
    And the run error includes a teardown failure note
    And the instance is destroyed

  Scenario: Create cache subdirectories after mounting the volume
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the mount command creates cache subdirectories
    And the instance is destroyed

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
    And the instance is destroyed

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
    And the instance is destroyed

  Scenario: Allow disabling cache directory creation
    Given a ready backend and sync pipeline
    And cache directory creation is disabled
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the mount command does not create cache subdirectories
    And the instance is destroyed
