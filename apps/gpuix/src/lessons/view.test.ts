import { describe, expect, it } from "vitest";

import { parseRecurringOverrides } from "../rpc/protocol.ts";

const response = {
  schema: "company-os.recurring-overrides.v1",
  companyId: "company-1",
  patterns: [{
    id: "recurring-override:abc",
    decisionKey: "capacity:next-week",
    recommendedOption: "Balanced",
    selectedOption: "Priority",
    count: 2,
    matureOutcomeEpisodeCount: 1,
    occurrences: [
      { episodeId: "episode-1", question: "Where should capacity go?", openedAt: "2026-09-14T12:00:00Z", reason: "A customer escalated.", hasMatureOutcomeEvidence: true },
      { episodeId: "episode-2", question: "Where should capacity go?", openedAt: "2026-09-13T12:00:00Z", reason: "A customer escalated.", hasMatureOutcomeEvidence: false },
    ],
  }],
} as const;

describe("recurring override projection", () => {
  it("accepts evidence without turning it into a result claim", () => {
    const parsed = parseRecurringOverrides(response);
    expect(parsed.patterns[0]).toMatchObject({ selectedOption: "Priority", matureOutcomeEpisodeCount: 1 });
    expect(JSON.stringify(parsed).toLowerCase()).not.toMatch(/success|improved|roi/);
  });

  it("refuses an inconsistent evidence count", () => {
    expect(() => parseRecurringOverrides({
      ...response,
      patterns: [{ ...response.patterns[0], count: 3 }],
    })).toThrow(/inconsistent decision evidence/);
  });
});
