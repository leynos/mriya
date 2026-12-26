Feature: mriya init prepares a cache volume

  Scenario: Prepare a cache volume and update configuration
    Given a ready init workflow
    And the formatter succeeds
    When I prepare the cache volume
    Then the init result is successful
    And the volume is formatted
    And the config is updated
    And the formatted volume is retained
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface formatting failures and still clean up
    Given a ready init workflow
    And the formatter fails with exit code "1"
    When I prepare the cache volume
    Then the init error kind is "format"
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Reject overwriting an existing volume ID without force
    Given a ready init workflow
    And configuration already contains a volume id
    When I prepare the cache volume
    Then the init error kind is "config"
    And the volume is not created

  Scenario: Allow overwriting an existing volume ID with force
    Given a ready init workflow
    And configuration already contains a volume id
    And force overwrite is enabled
    And the formatter succeeds
    When I prepare the cache volume
    Then the init result is successful
    And the config is updated

  Scenario: Reject an impossible boot-volume request before allocating cache
    Given a ready init workflow
    And the boot-volume preflight fails
    When I prepare the cache volume
    Then the init error kind is "provision"
    And the boot-volume preflight ran before the cache allocation
    And the volume is not created

  Scenario: Refuse to replace a volume ID the environment supplies
    Given a ready init workflow
    And the environment supplies volume id "env-volume"
    And force overwrite is enabled
    When I prepare the cache volume
    Then the init error kind is "config"
    And the volume is not created

  Scenario: Refuse to replace a volume ID the environment and file both supply
    Given a ready init workflow
    And configuration already contains a volume id
    And the environment supplies volume id "vol-existing"
    And force overwrite is enabled
    When I prepare the cache volume
    Then the init error kind is "config"
    And the volume is not created

  Scenario: Surface volume creation failures
    Given a ready init workflow
    And volume creation fails
    When I prepare the cache volume
    Then the init error kind is "volume"

  Scenario: Surface provisioning failures
    Given a ready init workflow
    And instance provisioning fails
    When I prepare the cache volume
    Then the init error kind is "provision"

  Scenario: Surface readiness failures and still clean up
    Given a ready init workflow
    And instance readiness fails
    When I prepare the cache volume
    Then the init error kind is "wait"
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure before formatting
    Given a ready init workflow
    And a short SSH readiness policy
    And SSH authentication always fails
    When I prepare the cache volume
    Then the init error kind is "ssh-readiness"
    And the volume is not formatted
    And the cache volume is detached before teardown
    And the instance is cleaned up
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure when cleanup also fails
    Given a ready init workflow
    And a short SSH readiness policy
    And SSH authentication always fails
    And cleanup fails
    When I prepare the cache volume
    Then the init error kind is "ssh-readiness"
    And the init error mentions the cleanup failure
    And the init error mentions the cache detach failure
    And the instance is retained

  Scenario: Surface detachment failures and still teardown
    Given a ready init workflow
    And the formatter succeeds
    And volume detachment fails
    When I prepare the cache volume
    Then the init error kind is "cleanup"
    And the init error mentions the cache detach failure
    And the instance is retained

  Scenario: Surface teardown failures after success
    Given a ready init workflow
    And the formatter succeeds
    And teardown fails
    When I prepare the cache volume
    Then the init error kind is "cleanup"
    And the init error mentions the cleanup failure
    And the retained volume is named with configuration instructions

  Scenario: Preserve the format failure when teardown also fails
    Given a ready init workflow
    And the formatter fails with exit code "1"
    And teardown fails
    When I prepare the cache volume
    Then the init error kind is "format"
    And the init error mentions the cleanup failure

  Scenario: Retain the helper when formatting fails and detachment also fails
    Given a ready init workflow
    And the formatter fails with exit code "1"
    And volume detachment fails
    When I prepare the cache volume
    Then the init error kind is "format"
    And the init error mentions the cleanup failure
    And the init error mentions the cache detach failure
    And the instance is retained

  Scenario: Refuse an init when the project has no SSH keys
    Given a ready init workflow
    And the init project key listing is empty
    When I prepare the cache volume
    Then the init error kind is "ssh-access"
    And the init error is exactly the no-project-keys refusal
    And the init project key status was queried for the requested project
    And no helper instance is created
    And the volume is not created

  Scenario: Refuse an init when the key listing is forbidden
    Given a ready init workflow
    And the init project key listing is forbidden
    When I prepare the cache volume
    Then the init error kind is "ssh-access"
    And the init error is exactly the unconfirmed-listing refusal
    And the init error does not claim the project has no keys
    And no helper instance is created
    And the volume is not created

  Scenario: Refuse an init before allocation when the identity file is missing
    Given a ready init workflow
    And the init configured SSH identity file is missing
    When I prepare the init SSH access with the CLI sequence
    Then the init error kind is "ssh-access"
    And the init error is exactly the missing-identity refusal
    And no helper instance is created
    And the volume is not created

  Scenario: Refuse an ephemeral init before allocation when key generation fails
    Given a ready init workflow
    And the init SSH access mode is "ephemeral"
    And ephemeral init key generation fails
    When I prepare the cache volume with the prepared SSH access
    Then the init error kind is "ssh-access"
    And the init error is exactly the key-generation failure
    And no helper instance is created
    And the volume is not created

  Scenario: External SSH access skips the project-key query for init
    Given a ready init workflow
    And the init SSH access mode is "external"
    And the formatter succeeds
    When I prepare the cache volume with the prepared SSH access
    Then the init result is successful
    And the init project key status was not queried
    And the helper instance is created exactly once
    And the instance is destroyed exactly once

  Scenario: Ephemeral init gives the helper only the key script
    Given a ready init workflow
    And the init SSH access mode is "ephemeral"
    And the caller supplied cloud-init user data
    And the formatter succeeds
    When I prepare the cache volume with the prepared SSH access
    Then the init result is successful
    And the init project key status was not queried
    And the helper instance is created exactly once
    And the created helper request carries only the key-installation script
    And the preflight request keeps the caller cloud-init user data
    And the created helper request attaches the created cache volume
    And the ephemeral init key directory is removed after teardown

  Scenario: Give actionable guidance when helper SSH authentication times out
    Given a ready init workflow
    And a short SSH readiness policy
    And SSH authentication is refused with a publickey denial
    When I prepare the cache volume
    Then the init error kind is "ssh-readiness"
    And the init error gives authentication guidance
    And the volume is not formatted
    And the cache volume is detached before teardown
    And the instance is destroyed exactly once
  Scenario: Surface cleanup failures and still report the volume
    Given a ready init workflow
    And the formatter succeeds
    And cleanup fails
    When I prepare the cache volume
    Then the init error kind is "cleanup"
    And the retained volume is named with configuration instructions

  Scenario: Keep a formatted volume recoverable when the config write fails
    Given a ready init workflow
    And the formatter succeeds
    And the configuration write fails
    When I prepare the cache volume
    Then the init error kind is "config"
    And the retained volume is named with configuration instructions
    And the formatted volume is retained
    And the instance is cleaned up
