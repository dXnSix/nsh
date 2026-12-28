// Zero-Playwright visual capture reference suite for old `nsh` (`nsh test --target macos`).
import { open, test } from "nsh/test";

const OUT_DIR = "artifacts-temp/screenshots/strict-port-galleries/macos/nsh";

test("gallery desktop light", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.waitFor("Stocks");
  await app.screenshot(`${OUT_DIR}/gallery-desktop-light.png`);
});

test("gallery desktop dark", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "dark",
  });
  await app.waitFor("Stocks");
  await app.screenshot(`${OUT_DIR}/gallery-desktop-dark.png`);
});

test("gallery-ui light", async () => {
  const app = await open("../../nsh-gallery-ui/tests/App.tsx", {
    platform: "macos",
    width: 800,
    height: 600,
    colorScheme: "light",
  });
  await app.waitFor("appearance light");
  await app.screenshot(`${OUT_DIR}/gallery-ui-light.png`);
});

test("gallery-ui dark", async () => {
  const app = await open("../../nsh-gallery-ui/tests/App.tsx", {
    platform: "macos",
    width: 800,
    height: 600,
    colorScheme: "dark",
  });
  await app.waitFor("appearance dark");
  await app.screenshot(`${OUT_DIR}/gallery-ui-dark.png`);
});

test("dialog-swap open first", async () => {
  const app = await open("./fixtures/dialog-swap.tsx", {
    platform: "macos",
    width: 500,
    height: 600,
    colorScheme: "light",
  });
  await app.press("Open first");
  await app.waitFor("First sheet");
  await app.screenshot(`${OUT_DIR}/dialog-swap.png`);
});

test("button demo", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("role:button[Button]");
  await app.waitFor("Hold to confirm");
  await app.screenshot(`${OUT_DIR}/button-demo.png`);
});

test("input demo", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("role:button[Input]");
  await app.waitFor("Account");
  await app.screenshot(`${OUT_DIR}/input-demo.png`);
});

test("data-table demo", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("role:button[DataTable]");
  await app.waitFor("Apple 1");
  await app.press("label:Toggle live updates");
  await app.waitFor("Paused");
  await app.screenshot(`${OUT_DIR}/data-table-demo.png`);
});

test("charts demo", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("role:button[Plot]");
  await app.waitFor("Live price");
  await app.screenshot(`${OUT_DIR}/charts-demo.png`);
});

test("rich-editor demo", async () => {
  const app = await open("../App.tsx", {
    platform: "macos",
    width: 1280,
    height: 900,
    colorScheme: "light",
  });
  await app.press("role:button[RichEditor]");
  await app.waitFor("Tab indents an item, Shift-Tab outdents it");
  await app.screenshot(`${OUT_DIR}/rich-editor-demo.png`);
});
