Feature: Latency ranking reports
  The report crate ranks probe records by p99 latency within each
  target/probe group and renders Markdown, CSV and JSON tables.

  Scenario: Ranking sources by p99 latency
    Given a probe record from "probe-a" with p99 1500 nanoseconds
    And a probe record from "probe-b" with p99 300 nanoseconds
    And a probe record from "probe-c" with p99 900 nanoseconds
    When I rank the records
    Then rank 1 belongs to "probe-b"
    And there is exactly 1 winner

  Scenario: Markdown report marks the winner
    Given a probe record from "probe-a" with p99 1500 nanoseconds
    And a probe record from "probe-b" with p99 300 nanoseconds
    When I rank the records
    And I render the report as markdown
    Then the output contains "probe-b"
    And the output contains a winner marker

  Scenario: CSV report contains every source
    Given a probe record from "probe-a" with p99 1500 nanoseconds
    And a probe record from "probe-b" with p99 300 nanoseconds
    When I rank the records
    And I render the report as csv
    Then the output contains "probe-a"
    And the output contains "probe-b"

  Scenario: Interval log offline re-analysis
    Given an interval log with the samples 1000,2000,3000
    When I re-analyze the interval log
    Then the re-analyzed summary has 3 samples
