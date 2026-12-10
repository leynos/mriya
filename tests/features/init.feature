Feature: mriya init prepares a cache volume

  Scenario: Prepare a cache volume and update configuration
    Given a ready init workflow
    And the formatter succeeds
    When I prepare the cache volume
    Then the init result is successful
    And the new volume is waited for before attachment
    And the formatter is torn down
    And the volume is formatted
    And the config is updated
    And the instance is destroyed exactly once

  Scenario: Surface formatting failures and still teardown
    Given a ready init workflow
    And the formatter fails with exit code "1"
    When I prepare the cache volume
    Then the init error kind is "format"
    And the owned volume is deleted
    And the instance is destroyed exactly once

  Scenario: Never delete a volume that was already configured
    Given a ready init workflow
    And configuration already contains a volume id
    When I prepare the cache volume
    Then the init error kind is "config"
    And no volume is deleted
    And the volume is not created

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

  Scenario: Surface volume readiness failures and delete the owned volume
    Given a ready init workflow
    And volume readiness fails
    When I prepare the cache volume
    Then the init error kind is "volume"
    And the owned volume is deleted

  Scenario: Surface provisioning failures
    Given a ready init workflow
    And instance provisioning fails
    When I prepare the cache volume
    Then the init error kind is "provision"

  Scenario: Retain the volume when provisioning cannot confirm detachment
    Given a ready init workflow
    And instance provisioning fails with a possibly attached cache
    When I prepare the cache volume
    Then the init error kind is "provision"
    And no volume is deleted
    And the init error names the retained volume

  Scenario: Surface readiness failures and still teardown
    Given a ready init workflow
    And instance readiness fails
    When I prepare the cache volume
    Then the init error kind is "wait"
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure before formatting
    Given a ready init workflow
    And a short SSH readiness policy
    And SSH authentication always fails
    When I prepare the cache volume
    Then the init error kind is "ssh-readiness"
    And the volume is not formatted
    And the cache volume is detached before teardown
    And the instance is destroyed exactly once

  Scenario: Surface SSH authentication failure when cache detachment also fails
    Given a ready init workflow
    And a short SSH readiness policy
    And SSH authentication always fails
    And volume detachment fails
    When I prepare the cache volume
    Then the init error kind is "ssh-readiness"
    And the init error mentions the cache detach failure
    And the instance is retained

  Scenario: Surface ordered-teardown failures after formatting
    Given a ready init workflow
    And the formatter succeeds
    And volume detachment fails
    When I prepare the cache volume
    Then the init error kind is "teardown"
    And the instance is retained
    And no volume is deleted

  Scenario: Report the retained volume when rollback deletion fails
    Given a ready init workflow
    And the formatter fails with exit code "1"
    And volume deletion fails
    When I prepare the cache volume
    Then the init error kind is "format"
    And the init error names the retained volume

  Scenario: Delete the detached volume when the formatter destroy fails
    Given a ready init workflow
    And the formatter succeeds
    And teardown fails
    When I prepare the cache volume
    Then the init error kind is "teardown"
    And the owned volume is deleted

  Scenario: Report the retained volume when destroy and deletion both fail
    Given a ready init workflow
    And the formatter succeeds
    And teardown fails
    And volume deletion fails
    When I prepare the cache volume
    Then the init error kind is "teardown"
    And the init error names the retained volume

  Scenario: Surface teardown failures after success
    Given a ready init workflow
    And the formatter succeeds
    And teardown fails
    When I prepare the cache volume
    Then the init error kind is "teardown"

  Scenario: Preserve the format failure when teardown also fails
    Given a ready init workflow
    And the formatter fails with exit code "1"
    And teardown fails
    When I prepare the cache volume
    Then the init error kind is "format"
    And the init error includes a teardown failure note
    And the instance is destroyed exactly once

  Scenario: Retain the helper when formatting fails and detachment also fails
    Given a ready init workflow
    And the formatter fails with exit code "1"
    And volume detachment fails
    When I prepare the cache volume
    Then the init error kind is "format"
    And the init error includes a teardown failure note
    And the init error mentions the cache detach failure
    And the instance is retained
