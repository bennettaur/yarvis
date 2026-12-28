import { expect, test } from "../fixture";

/** The server finds teammates in a live tmux server, which the demo has none of. */
const TEAM = [
  { name: "payments-api", work: "coding", lastAction: "Edit PaymentStep.tsx" },
  { name: "tests", work: "testing", lastAction: "Bash bun test" },
  { name: "reviewer", work: "reviewing", lastAction: "Read payment-step.test.ts" },
];

test("teammates", async ({ demo, page }) => {
  let running = false;
  await page.route("**/api/workspaces/*/teammates", (route) =>
    route.fulfill({
      json: {
        tmuxMissing: false,
        teammates: running
          ? TEAM.map((teammate, pane) => ({
              ...teammate,
              id: `ws-teammate:demo/4242/${pane}`,
              scrolledInTmux: false,
              model: "claude-opus-5-6",
            }))
          : [],
      },
    }),
  );
  await demo.openTab("Workspaces");
  await demo.click(page.getByText("Payment step", { exact: true }));
  await demo.click(page.getByRole("button", { name: "Teammates", exact: true }));
  await expect(page.getByText("No agent team is running")).toBeVisible();
  await demo.shot("no team");

  running = true;
  await expect(page.getByText("Done. The payment step")).toHaveCount(3, { timeout: 30_000 });
  await demo.shot("grid");

  await demo.click(page.getByRole("button", { name: "Show tests at full width" }));
  await demo.click(page.getByRole("button", { name: /^reviewer/ }));
  await demo.shot("one at full width and one folded");

  const tests = page.getByRole("region", { name: "tests" });
  await demo.click(tests.locator(".xterm"));
  await page.keyboard.type("Also cover an expired card", { delay: 40 });
  await expect(tests.getByText("Also cover an expired card")).toBeVisible();
  await demo.shot("typing to a teammate");

  await demo.click(page.getByRole("button", { name: "Row", exact: true }));
  const first = await page.getByRole("region", { name: "payments-api" }).boundingBox();
  expect((await tests.boundingBox())?.y).toBe(first?.y);
  await demo.shot("row");
});
