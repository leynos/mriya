Feature: Scaleway ephemeral SSH access

  Scenario: Ephemeral key authenticates ubuntu and root and is removed after teardown
    Given valid Scaleway credentials and an ephemeral SSH access configuration
    When I provision an ephemeral-key instance and run whoami as ubuntu then root
    Then the ubuntu whoami reports ubuntu
    And the root whoami reports root
    And the ephemeral key directory is removed after teardown
