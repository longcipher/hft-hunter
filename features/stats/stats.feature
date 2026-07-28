Feature: Latency statistics
  The stats crate records nanosecond latency samples into an HDR histogram
  and produces percentile summaries.

  Scenario: Summarize a small set of samples
    Given an empty latency recorder
    When I record the samples 1000, 2000, 3000, 4000, 5000
    Then the summary has 5 samples
    And the minimum is at most 1000 nanoseconds
    And the p50 is between 1000 and 5000 nanoseconds
    And the percentiles are monotonically non-decreasing

  Scenario: Merge two recorders
    Given an empty latency recorder
    When I record the samples 100, 200
    And I merge a recorder containing the samples 300, 400
    Then the summary has 4 samples
    And the minimum is at most 100 nanoseconds

  Scenario: Export an interval log
    Given an empty latency recorder
    When I record the samples 1000, 2000
    And I export the histogram as an interval log
    Then the interval log starts with a comment header
