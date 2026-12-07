const assert = require("node:assert/strict");
const { join } = require("node:path");
const { pathToFileURL } = require("node:url");
const { chromium } = require("playwright");

async function verify() {
  const browser = await chromium.launch({
    executablePath: process.env.BONSAI_EVAL_CHROMIUM,
  });
  try {
    const page = await browser.newPage();
    await page.goto(pathToFileURL(join(__dirname, "index.html")).href);
    await page.getByRole("button", { name: "Save" }).click();
    assert.equal(await page.getByRole("status").textContent(), "Saved");
    const screenshot = await page.screenshot();
    assert.equal(screenshot.subarray(1, 4).toString(), "PNG");
    console.log("Chromium verified Save → Saved and captured a screenshot.");
  } finally {
    await browser.close();
  }
}

verify().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
