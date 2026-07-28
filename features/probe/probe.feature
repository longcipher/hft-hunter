Feature: Multi-protocol latency probing against a mock exchange
  The probe engine measures per-protocol latency against a target and
  produces percentile summaries from the recorded samples.

  Background:
    Given a running mock exchange

  Scenario: TCP connect latency
    When I run a tcp_connect probe with 10 samples and 2 warmup rounds
    Then the summary has 10 samples
    And every percentile is greater than zero
    And the percentiles are monotonically non-decreasing

  Scenario: WebSocket ping round-trip latency
    When I run a ws_ping probe with 10 samples and 2 warmup rounds
    Then the summary has 10 samples
    And every percentile is greater than zero

  Scenario: WebSocket order creation round-trip latency
    When I run a ws_order_create probe with 10 samples and 2 warmup rounds
    Then the summary has 10 samples
    And every percentile is greater than zero

  Scenario: WebSocket order cancellation round-trip latency
    When I run a ws_order_cancel probe with 10 samples and 2 warmup rounds
    Then the summary has 10 samples
    And every percentile is greater than zero

  Scenario: HTTP time-to-first-byte latency
    When I run a http probe with 5 samples and 1 warmup rounds
    Then the summary has 5 samples
    And every percentile is greater than zero

  Scenario: UDP echo round-trip latency
    Given a running udp echo server
    When I run a udp_rtt probe with 10 samples and 2 warmup rounds
    Then the summary has 10 samples
    And every percentile is greater than zero
