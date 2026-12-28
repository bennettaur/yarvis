import { describe, expect, it } from "bun:test";
import { DEFAULT_MUTATION_TESTING_CONFIG, mutationBudgetText } from "./mutationTestingConfig";

describe("mutationBudgetText", () => {
  it("names only the budgets the user set", () => {
    const text = (planningBudgetUsd: number, explanationBudgetUsd: number) =>
      mutationBudgetText({
        ...DEFAULT_MUTATION_TESTING_CONFIG,
        planningBudgetUsd,
        explanationBudgetUsd,
      });
    expect(text(0, 0)).toBeNull();
    expect(text(1, 0)).toBe("Planning is budgeted at $1.00 and may cost more.");
    expect(text(0, 0.5)).toBe("Explaining what survives is budgeted at $0.50 and may cost more.");
    expect(text(1, 0.5)).toContain("are budgeted at $1.50");
  });
});
