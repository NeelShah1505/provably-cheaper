import { expect, test, type Page } from "@playwright/test";
import { mockCompressionPreview, mockPoliciesSession } from "./mock-gateway";

/**
 * Pages built from the design tokens look the same whatever the visitor's OS colour scheme.
 *
 * The design system is light-only (`color-scheme: light` in app/globals.css, docs/design.md).
 * A Tailwind `dark:` utility, or any colour that answers `prefers-color-scheme`, repaints
 * part of a light page when the OS is dark: the policies page painted its "Enterprise P2"
 * chip dark green on a light card. So every element's computed colours are read with the
 * light scheme, then with the dark one, and must not differ. Needs no gateway: the few
 * responses the pages load are stood in for (`mock-gateway.ts`).
 */

test.skip(({ isMobile }) => isMobile, "colours do not depend on the viewport");

/** Every colour each element in the page computes to, in document order. */
function computedColours(page: Page) {
  return page.evaluate(() =>
    Array.from(document.querySelectorAll("body *"), (element) => {
      const style = getComputedStyle(element);
      const label = `${element.tagName.toLowerCase()}.${element.getAttribute("class") ?? ""}`.slice(0, 100);
      const colours = [
        style.color,
        style.backgroundColor,
        style.backgroundImage,
        style.borderTopColor,
        style.borderRightColor,
        style.borderBottomColor,
        style.borderLeftColor,
        style.outlineColor,
        style.boxShadow,
        style.fill,
        style.stroke,
        style.colorScheme,
      ].join(" | ");
      return `${label} → ${colours}`;
    }),
  );
}

/**
 * Let colour transitions finish (buttons use `transition-all`), so neither reading catches
 * a colour halfway. Infinite animations never finish and are left alone.
 */
function settle(page: Page) {
  return page.evaluate(async () => {
    const finite = document
      .getAnimations()
      .filter((animation) => Number.isFinite(animation.effect?.getComputedTiming().endTime ?? Infinity));
    await Promise.all(finite.map((animation) => animation.finished.catch(() => undefined)));
  });
}

async function expectSameInDarkMode(page: Page) {
  await page.emulateMedia({ colorScheme: "light" });
  await settle(page);
  const light = await computedColours(page);
  await page.emulateMedia({ colorScheme: "dark" });
  await settle(page);
  const dark = await computedColours(page);
  expect(dark.length).toBe(light.length);
  const changed = light.flatMap((before, index) => {
    const after = dark[index] ?? "";
    return before === after ? [] : [`${before}\n    dark: ${after.split(" → ")[1]}`];
  });
  expect(changed, `colours that change in dark mode:\n${changed.join("\n")}`).toEqual([]);
}

test("a058 /compress looks the same in light and dark mode, results included", async ({ page }) => {
  await mockCompressionPreview(page);
  await page.goto("/compress");
  await page.getByRole("button", { name: "Preview compression →" }).click();
  await expect(page.getByText("Cache-busting pattern detected")).toBeVisible();
  await expectSameInDarkMode(page);
});

test("the policies page looks the same in light and dark mode, its block and error states included", async ({
  page,
}) => {
  await mockPoliciesSession(page);
  await page.goto("/policies");
  await expect(page.getByText("Block a retired model")).toBeVisible();

  // The states that used raw palette colours: the selected "Block Request" action, the
  // "Enterprise P2" chip (always shown), and the raw-JSON error.
  await page.getByRole("button", { name: /Block Request/ }).click();
  await page.getByLabel("Policy Name").fill("Colour check");
  await page.getByRole("button", { name: "Advanced: Raw Policy JSON DSL" }).click();
  await page.locator("#rules").fill("not json");
  await page.getByRole("button", { name: "Create Policy" }).click();
  // Filtered: Next.js's empty route announcer is an alert too.
  await expect(page.getByRole("alert").filter({ hasText: "Invalid JSON syntax" })).toBeVisible();
  await expectSameInDarkMode(page);
});
