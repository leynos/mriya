Feature: Remote execution via mriya run

  Scenario: Propagate remote exit codes through the CLI orchestrator
    Given a ready backend and sync pipeline
    And the scripted runner returns exit code "7"
    When I orchestrate a remote run for "cargo test"
    Then the run result exit code is "7"
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface sync failures and still clean up
    Given a ready backend and sync pipeline
    And sync fails with status "12"
    When I orchestrate a remote run for "cargo test"
    Then the run error mentions sync failure
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface cleanup failure after success
    Given a backend that fails during teardown
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "echo ok"
    Then teardown failure is reported
    And the instance destroy was attempted exactly once
    And the failed server is reported as residual

  Scenario: Mount cache volume before syncing when volume ID is configured
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the run result exit code is "0"
    And the cache volume is mounted before files are synced
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Continue execution when volume mount fails
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command fails
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the run result exit code is "0"
    And files are still synced and the remote command still runs after the failed mount
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Route Cargo caches to the mounted cache volume
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the remote command routes Cargo caches to the volume
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Allow disabling cache routing
    Given a ready backend and sync pipeline
    And cache routing is disabled
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo test"
    Then the remote command does not route Cargo caches
    And the instance is cleaned up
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
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface cloud-init provisioning check failures and still clean up
    Given a ready backend and sync pipeline
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init check fails
    When I orchestrate a remote run for "echo ok"
    Then the run error mentions provisioning failure
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface cloud-init provisioning timeout and still clean up
    Given a ready backend and sync pipeline
    And cloud-init user data is configured
    And the rsync step succeeds
    And cloud-init provisioning times out
    When I orchestrate a remote run for "echo ok"
    Then the run error is a provisioning timeout
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Create cache subdirectories after mounting the volume
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the mount command creates cache subdirectories
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Allow disabling cache directory creation
    Given a ready backend and sync pipeline
    And cache directory creation is disabled
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "cargo build"
    Then the mount command does not create cache subdirectories
    And the instance is cleaned up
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
    And the instance is cleaned up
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
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure and a failed cleanup
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And a volume ID "vol-12345" is configured
    And a short SSH readiness policy
    And SSH authentication always fails
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH readiness failure
    And the run error includes a cleanup failure note
    And the instance destroy was attempted exactly once
    And the failed server is reported as residual

  Scenario: Surface a cache mount transport failure and clean up
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command fails over SSH with status "255"
    When I orchestrate a remote run for "cargo build"
    Then the run error is a cache mount failure
    And the run error names the mount destination
    And no files are synced and no remote command runs
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface a cache mount call without an exit status
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command terminates without an exit status
    When I orchestrate a remote run for "cargo build"
    Then the run error is a cache mount failure
    And no files are synced and no remote command runs
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface a cache mount that cannot start
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command cannot be started
    When I orchestrate a remote run for "cargo build"
    Then the run error is a mount failure
    And no files are synced and no remote command runs
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface a backend readiness failure and still teardown
    Given a ready backend and sync pipeline
    And the backend readiness wait fails
    When I orchestrate a remote run for "cargo test"
    Then the run error is a backend readiness failure
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Preserve the remote exit status when teardown fails
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And the scripted runner returns exit code "7"
    When I orchestrate a remote run for "cargo test"
    Then teardown failure is reported
    And the preserved remote exit code is "7"
    And the instance destroy was attempted exactly once
    And the failed server is reported as residual

  Scenario: Report a missing remote status when teardown fails
    Given a ready backend and sync pipeline
    And a backend that fails during teardown
    And the remote command terminates without an exit status
    When I orchestrate a remote run for "cargo test"
    Then teardown failure is reported
    And the teardown error reports a missing remote exit status
    And the instance destroy was attempted exactly once
    And the failed server is reported as residual

  Scenario: Route Cargo caches for a sync workload
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "sync"
    Then the run result exit code is "0"
    And the cache volume is mounted before files are synced
    And the remote command routes Cargo caches to the volume
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Route Cargo caches for an umount workload
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And the mount command succeeds
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run for "umount"
    Then the run result exit code is "0"
    And the cache volume is mounted before files are synced
    And the remote command routes Cargo caches to the volume
    And the instance is cleaned up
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
    And the run error includes a cleanup failure note
    And the instance is retained

  Scenario: Refuse a project-key run when the project has no SSH keys
    Given a ready backend and sync pipeline
    And the project key listing is empty
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH access failure
    And the run error is exactly the no-project-keys refusal
    And no instance is created
    And no teardown is attempted

  Scenario: Check the project the run request targets for SSH keys
    Given a ready backend and sync pipeline
    And the run request targets project "other-project"
    And the project key listing is empty
    When I orchestrate a remote run for "cargo test"
    Then the project key status was queried for the requested project
    And the run error is an SSH access failure
    And no instance is created

  Scenario: Refuse a project-key run when the key listing is forbidden
    Given a ready backend and sync pipeline
    And the project key listing is forbidden
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH access failure
    And the run error is exactly the unconfirmed-listing refusal
    And the run error does not claim the project has no keys
    And no instance is created
    And no teardown is attempted

  Scenario: Refuse a run before allocation when the identity file is missing
    Given a ready backend and sync pipeline
    And the configured SSH identity file is missing
    When I orchestrate a remote run with the prepared SSH access
    Then the run error is an SSH access failure
    And the run error is exactly the missing-identity refusal
    And no instance is created

  Scenario: Refuse an ephemeral run before allocation when key generation fails
    Given a ready backend and sync pipeline
    And the SSH access mode is "ephemeral"
    And ephemeral key generation fails
    When I orchestrate a remote run with the prepared SSH access
    Then the run error is an SSH access failure
    And the run error is exactly the key-generation failure
    And no instance is created

  Scenario: Refuse an ephemeral run when cloud-init user-data cannot be composed
    Given a ready backend and sync pipeline
    And the SSH access mode is "ephemeral"
    And cloud-init user data is unsupported plain text
    When I orchestrate a remote run with the prepared SSH access
    Then the run error is an SSH access failure
    And the run error is exactly the user-data composition refusal
    And no instance is created

  Scenario: External SSH access skips the project-key query and proceeds
    Given a ready backend and sync pipeline
    And the SSH access mode is "external"
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run with the prepared SSH access
    Then the run result exit code is "0"
    And the project key status was not queried
    And the instance is created exactly once
    And the instance is destroyed exactly once

  Scenario: Ephemeral SSH access installs the script alone and removes the key
    Given a ready backend and sync pipeline
    And the SSH access mode is "ephemeral"
    And cloud-init is already finished
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run with the prepared SSH access
    Then the run result exit code is "0"
    And the project key status was not queried
    And the instance is created exactly once
    And the created instance request carries the key-installation script
    And the ephemeral key directory is removed after teardown

  Scenario: Ephemeral SSH access composes cloud-config into multipart user-data
    Given a ready backend and sync pipeline
    And the SSH access mode is "ephemeral"
    And cloud-init user data is a cloud-config document
    And cloud-init is already finished
    And the scripted runner returns exit code "0"
    When I orchestrate a remote run with the prepared SSH access
    Then the run result exit code is "0"
    And the project key status was not queried
    And the created instance request carries composed multipart user-data
    And the ephemeral key directory is removed after teardown

  Scenario: Give actionable guidance when SSH authentication is refused
    Given a ready backend and sync pipeline
    And a volume ID "vol-12345" is configured
    And a short SSH readiness policy
    And SSH authentication is refused with a publickey denial
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH readiness failure
    And the run error names the configured user and identity
    And the run error gives authentication guidance
    And no files are synced and no remote command runs
    And no cache mount is attempted
    And the instance is destroyed exactly once

  Scenario: Classify a non-publickey SSH failure as a connection failure
    Given a ready backend and sync pipeline
    And a short SSH readiness policy
    And SSH authentication fails with a connection refusal
    When I orchestrate a remote run for "cargo test"
    Then the run error is an SSH readiness failure
    And the run error classifies the probe as a connection failure
    And the instance is destroyed exactly once
